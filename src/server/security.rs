//! Dashboard auth + API-key store (parity-lite of the original dashboard
//! JWT/session and `/api/keys` management).
//!
//! Bootstrap policy (parity with the original's first deployment): the admin
//! password defaults to "CHANGEME" until it is changed. `OMNIROUTE_ADMIN_PASSWORD`
//! env pins the password at boot. Records persist in
//! `$DATA_DIR/dashboard-auth.json` as PBKDF2-HMAC-SHA256 (legacy salted
//! sha256 records verify once and upgrade on login). Sessions are in-memory
//! bearer tokens (7-day TTL). The CHANGEME default is loopback-only at the
//! login endpoint: a known password must never authenticate from the LAN.

use sha2::{Digest, Sha256};
use std::sync::RwLock;

pub const CHANGEME: &str = "CHANGEME";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DashboardAuth {
    pub salt: String,
    pub password_sha256: String,
    pub created_at_ms: u128,
    /// KDF that produced `password_sha256`: `pbkdf2-hmac-sha256` for real
    /// passwords; absent on legacy records (single salted sha256) and on
    /// the public CHANGEME default, whose hash protects nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf_iterations: Option<u32>,
    /// True only for the untouched CHANGEME bootstrap, so checking it
    /// never costs a PBKDF2 run. Legacy records lack it and fall back to
    /// the cheap legacy-hash comparison.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default_password: bool,
    /// Restored from a redacted backup: no password can satisfy this
    /// record; login stays locked until reset-password / env password.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub redacted_placeholder: bool,
}

/// OWASP-recommended PBKDF2-HMAC-SHA256 work factor.
pub const PASSWORD_PBKDF2_ITERATIONS: u32 = 600_000;
pub const PASSWORD_KDF: &str = "pbkdf2-hmac-sha256";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ApiKeyEntry {
    pub id: String,
    pub name: String,
    pub key: String,
    /// "all" | "restricted" (parity: modelAccessMode)
    #[serde(default)]
    pub model_access_mode: String,
    #[serde(default)]
    pub allowed_models: Vec<String>,
    #[serde(default)]
    pub allowed_combos: Vec<String>,
    /// Per-key provider access (Bifrost-style deny-by-default when set):
    /// empty = every provider (back-compat for pre-existing keys);
    /// non-empty = only these provider ids may serve this key, whatever
    /// model/combo was named. Independent of `model_access_mode`: with
    /// mode "all" it restricts providers only; with "restricted" both
    /// scopes must admit (intersection). Enforced even for admin-role
    /// keys — an explicitly set list is never inert scope.
    #[serde(default)]
    pub allowed_providers: Vec<String>,
    #[serde(default, alias = "role")]
    pub role: String,
    #[serde(default = "default_key_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub no_log: bool,
    #[serde(default)]
    pub allow_usage_command: bool,
    #[serde(default)]
    pub usage_limit_enabled: bool,
    #[serde(default)]
    pub daily_usage_limit_usd: Option<f64>,
    #[serde(default)]
    pub weekly_usage_limit_usd: Option<f64>,
    #[serde(default)]
    pub chaos_mode_enabled: bool,
    /// standard | admin | restricted (parity: the original's key types)
    #[serde(default)]
    pub key_type: String,
    /// epoch ms; None = never expires
    #[serde(default)]
    pub expires_at_ms: Option<u128>,
    /// accumulated spend attributed to this key (USD, 0.0 when unpriced)
    #[serde(default)]
    pub cost_usd: f64,
    /// Spend in the current UTC day / epoch-week window (limit ledger).
    #[serde(default)]
    pub daily_spent_usd: f64,
    #[serde(default)]
    pub weekly_spent_usd: f64,
    /// Window stamps: UTC days since epoch, and days/7.
    #[serde(default)]
    pub spend_day: i64,
    #[serde(default)]
    pub spend_week: i64,
    /// Responses whose model had no published price: counted, costed 0.
    /// Surfaced so a spend limit's blind spot is visible, not silent.
    #[serde(default)]
    pub unpriced_requests: u64,
    #[serde(default)]
    pub created_at_ms: u128,
    #[serde(default)]
    pub last_used_at_ms: Option<u128>,
    #[serde(default)]
    pub total_requests: u64,
}

fn default_key_enabled() -> bool {
    true
}

impl ApiKeyEntry {
    /// Expiry is a hard stop, not just a dashboard status: an expired key
    /// must authenticate nowhere (inference, management, model scoping).
    /// `expires_at_ms` of 0 or None means the key never expires.
    pub fn is_expired_at(&self, now: u128) -> bool {
        matches!(self.expires_at_ms, Some(exp) if exp > 0 && exp <= now)
    }

    pub fn is_active_at(&self, now: u128) -> bool {
        self.enabled
            && !self.is_expired_at(now)
            && !self.key.contains("****")
            && !self.key.contains("\u{2022}\u{2022}")
    }

    /// Provider-access verdict for one candidate/provider id. Empty
    /// list admits all; a non-empty list is deny-by-default. Matching
    /// is case-insensitive, tolerates a trailing `/*` or `/` on the
    /// stored entry, treats `*` as all, and treats the free-lane
    /// spellings (`opencode` / `opencode-zen`) as one provider.
    pub fn provider_access_allows(&self, provider: &str) -> bool {
        if self.allowed_providers.is_empty() {
            return true;
        }
        let wanted = canonical_provider_id(provider);
        self.allowed_providers.iter().any(|allowed| {
            let allowed = allowed.trim();
            allowed == "*" || canonical_provider_id(allowed) == wanted
        })
    }

    fn roll_spend_windows(&mut self, now_ms: u128) {
        let day = (now_ms / 86_400_000) as i64;
        // Monday-start UTC weeks (epoch day 0 was a Thursday).
        let week = (day + 3) / 7;
        // Windows only roll forward: a clock rollback must not reset the
        // ledger and let the same budget be spent twice.
        if day > self.spend_day {
            self.spend_day = day;
            self.daily_spent_usd = 0.0;
        }
        if week > self.spend_week {
            self.spend_week = week;
            self.weekly_spent_usd = 0.0;
        }
    }

    /// Which spend limit (if any) this key has already reached at `now`.
    /// A limit of 0 blocks everything priced; unset means no limit.
    /// Unpriced models are refused exactly when a spend cap is in
    /// force. A cap of 0 is in force (it blocks everything), so the
    /// test is presence, not positivity — the dashboard field and
    /// enforcement share this predicate so they cannot disagree.
    pub fn unpriced_blocked(&self) -> bool {
        self.usage_limit_enabled
            && (self.daily_usage_limit_usd.is_some() || self.weekly_usage_limit_usd.is_some())
    }

    pub fn spend_limit_exceeded(&self, now_ms: u128) -> Option<&'static str> {
        if !self.usage_limit_enabled {
            return None;
        }
        let mut view = self.clone();
        view.roll_spend_windows(now_ms);
        if let Some(limit) = view.daily_usage_limit_usd {
            if view.daily_spent_usd >= limit {
                return Some("daily");
            }
        }
        if let Some(limit) = view.weekly_usage_limit_usd {
            if view.weekly_spent_usd >= limit {
                return Some("weekly");
            }
        }
        None
    }

    /// (daily, weekly) spend as of `now`, with stale windows rolled —
    /// yesterday's spend must not display as today's.
    pub fn spend_view(&self, now_ms: u128) -> (f64, f64) {
        let mut view = self.clone();
        view.roll_spend_windows(now_ms);
        (view.daily_spent_usd, view.weekly_spent_usd)
    }

    pub fn record_spend(&mut self, cost_usd: Option<f64>, now_ms: u128) {
        self.roll_spend_windows(now_ms);
        match cost_usd {
            Some(cost) if cost.is_finite() && cost > 0.0 => {
                self.cost_usd += cost;
                self.daily_spent_usd += cost;
                self.weekly_spent_usd += cost;
            }
            Some(_) => {}
            None => self.unpriced_requests += 1,
        }
    }
}

pub fn now_ms() -> u128 {
    crate::time::now_ms_u128()
}

fn hash_with_salt(password: &str, salt: &str) -> String {
    let mut h = Sha256::new();
    h.update(salt.as_bytes());
    h.update(b":");
    h.update(password.as_bytes());
    hex(&h.finalize())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Public helper for id generation (`key_`/`combo_` prefixes).
pub fn random_id(n: usize) -> String {
    random_hex(n)
}

fn random_hex(n: usize) -> String {
    (0..n).map(|_| format!("{:x}", rand::random::<u8>() % 16)).collect()
}

/// Sessions are stored by SHA-256 hash, never plaintext: a memory dump
/// or debug print of the session map must not yield live tokens.
fn session_key(token: &str) -> String {
    use sha2::Digest;
    hex(&sha2::Sha256::digest(token.as_bytes()))
}

fn session_record_binding(record: &DashboardAuth) -> String {
    use sha2::Digest;
    hex(&sha2::Sha256::digest(
        format!("{}:{}", record.salt, record.password_sha256).as_bytes(),
    ))
}

fn pbkdf2_hex(password: &str, salt: &str, iterations: u32) -> String {
    let mut key = [0u8; 32];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        std::num::NonZeroU32::new(iterations.max(1)).expect("non-zero"),
        salt.as_bytes(),
        password.as_bytes(),
        &mut key,
    );
    hex(&key)
}

fn hashed(password: &str) -> DashboardAuth {
    // 128-bit salt. The CHANGEME default stays on the legacy hash: it is a
    // published constant, PBKDF2 would only slow every fresh boot/test,
    // and loopback-only login is its actual protection.
    let salt = random_hex(32);
    if password == CHANGEME {
        return DashboardAuth {
            password_sha256: hash_with_salt(password, &salt),
            salt,
            created_at_ms: now_ms(),
            kdf: None,
            kdf_iterations: None,
            default_password: true,
            redacted_placeholder: false,
        };
    }
    DashboardAuth {
        password_sha256: pbkdf2_hex(password, &salt, PASSWORD_PBKDF2_ITERATIONS),
        salt,
        created_at_ms: now_ms(),
        kdf: Some(PASSWORD_KDF.to_string()),
        kdf_iterations: Some(PASSWORD_PBKDF2_ITERATIONS),
        default_password: false,
        redacted_placeholder: false,
    }
}

impl DashboardAuth {
    fn verify_password(&self, password: &str) -> bool {
        if self.is_redacted_placeholder() {
            return false;
        }
        if self.validate().is_err() {
            return false;
        }
        let candidate = match self.kdf.as_deref() {
            Some(PASSWORD_KDF) => pbkdf2_hex(
                password,
                &self.salt,
                self.kdf_iterations.unwrap_or(PASSWORD_PBKDF2_ITERATIONS),
            ),
            // Legacy record (or the CHANGEME default): single salted sha256.
            None => hash_with_salt(password, &self.salt),
            // Unknown KDF: never fall through to the weak legacy hash.
            Some(_) => return false,
        };
        crate::constant_time_eq(&self.password_sha256, &candidate)
    }

    /// Semantic validation of a loaded/restored record. A crafted record
    /// must not hang login (200M iterations), weaken it (1 iteration or an
    /// unknown KDF read as legacy SHA-256), or lock everyone out silently
    /// with an empty salt/hash.
    pub fn validate(&self) -> Result<(), String> {
        if self.salt.trim().is_empty() || self.salt.len() > 256 {
            return Err("dashboard auth salt is empty or oversized".into());
        }
        if self.password_sha256.len() != 64
            || !self.password_sha256.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Err("dashboard auth password hash is not a sha256 hex digest".into());
        }
        match self.kdf.as_deref() {
            None => {
                if self.kdf_iterations.is_some() {
                    return Err("dashboard auth has iterations but no kdf".into());
                }
            }
            Some(PASSWORD_KDF) => {
                let iters = self.kdf_iterations.unwrap_or(PASSWORD_PBKDF2_ITERATIONS);
                if !(100_000..=2_000_000).contains(&iters) {
                    return Err(format!(
                        "dashboard auth kdf_iterations {iters} outside 100000..=2000000"
                    ));
                }
            }
            Some(other) => return Err(format!("dashboard auth has unknown kdf '{other}'")),
        }
        Ok(())
    }

    /// Recompute the default-password flag from the hash itself: a crafted
    /// `default_password:false` on a CHANGEME hash must not lift the
    /// loopback-only rule, and `true` on a real password must not skip
    /// current-password verification. PBKDF2-of-CHANGEME is detected too.
    pub fn is_redacted_placeholder(&self) -> bool {
        self.redacted_placeholder
            || (self.password_sha256.len() == 64
                && self.password_sha256.chars().all(|c| c == '0'))
            || self.salt.contains("****")
    }

    fn normalized(mut self) -> Self {
        if self.is_redacted_placeholder() {
            self.redacted_placeholder = true;
            self.default_password = false;
        }
        self.default_password = self.verify_password(CHANGEME);
        self
    }

    fn is_default(&self) -> bool {
        self.default_password
            || (self.kdf.is_none()
                && crate::constant_time_eq(
                    &self.password_sha256,
                    &hash_with_salt(CHANGEME, &self.salt),
                ))
    }

    fn needs_kdf_upgrade(&self) -> bool {
        !self.redacted_placeholder
            && !self.default_password
            && (self.kdf.as_deref() != Some(PASSWORD_KDF)
                || self.kdf_iterations.unwrap_or(0) < PASSWORD_PBKDF2_ITERATIONS)
    }
}

/// Reset the persisted admin password without a running server
/// (parity: `bin/reset-password.mjs`). Returns the hash record written.
pub fn reset_password(data_dir: &std::path::Path, new_password: &str) -> std::io::Result<DashboardAuth> {
    let dir = if data_dir.as_os_str().is_empty() { std::path::Path::new(".") } else { data_dir };
    std::fs::create_dir_all(dir)?;
    let rec = hashed(new_password);
    let path = dir.join("dashboard-auth.json");
    // The record holds a password hash: write it without a world-readable
    // window (a plain `write` + `chmod` leaves one).
    crate::write_secret_file(&path, &serde_json::to_string_pretty(&rec).unwrap_or_default())?;
    Ok(rec)
}

/// Who a login attempt is counted against. A plain IP is the common
/// case; the two proxy buckets exist so a forwarded request whose
/// client cannot be named never collapses onto the operator's own
/// (loopback peer) bucket and locks the operator out:
///
/// - `UnparseableProxy`: a trusted proxy forwarded a client header
///   that does not parse (garbage/empty/obfuscated). Rotating junk
///   locks this bucket, nobody else.
/// - `ProxiedUnknown`: proxy indication headers are present but none
///   names a client IP (e.g. only `Via`/`X-Forwarded-Host`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LoginIdentity {
    Ip(std::net::IpAddr),
    UnparseableProxy,
    ProxiedUnknown,
}

impl From<std::net::IpAddr> for LoginIdentity {
    fn from(ip: std::net::IpAddr) -> Self {
        LoginIdentity::Ip(crate::normalize_ip(ip))
    }
}

/// Login lockout state under one lock, so checking the per-identity
/// and global ceilings and counting an attempt is one atomic step:
/// the old check-then-verify-then-count sequence let a parallel
/// burst overshoot the threshold while verifications were in flight.
#[derive(Default)]
struct LoginLockout {
    attempts: std::collections::HashMap<LoginIdentity, (u32, u128)>,
    /// Global failed-login bucket for non-operator lanes: per-IP
    /// alone lets rotating forwarded identities guess unbounded.
    /// A direct loopback operator attempt is exempt from this
    /// bucket and from its per-identity bucket, so neither an
    /// attacker rotating identities nor the operator's own typos
    /// can lock the operator out of their own machine. Proxied
    /// and remote lanes keep both ceilings; PBKDF2 cost and the
    /// verify-concurrency cap bound direct-loopback guessing.
    global: (u32, u128),
}

const LOGIN_WINDOW_MS: u128 = 15 * 60 * 1000;
const LOGIN_MAX_FAILS: u32 = 5;
/// Rotating forwarded identities share this ceiling per window.
/// Lower than the old 50: five guesses per identity is the unit,
/// and a personal gateway has no crowd of remote dashboard users
/// whose collective fat-fingering needs more headroom than this.
const LOGIN_GLOBAL_MAX_FAILS: u32 = 20;

enum PersistOutcome {
    Written,
    /// Read-only / no data dir: sessions are in-memory by design.
    Skipped,
    /// Write failed but the stale file was deleted: revocations
    /// are durable, freshly minted sessions are not persisted.
    DeletedFallback,
}

/// Why a password change did not happen.
#[derive(Debug)]
pub enum ChangePasswordError {
    /// The session/current-password proof was captured under an
    /// older record generation (or the keeper session is gone):
    /// a rotation/reset/revocation landed after the proof, so the
    /// proof no longer authorizes anything.
    Stale,
    /// Persistence failed; the old password is still live.
    Persist(String),
}

pub struct AuthStore {
    pub record: RwLock<DashboardAuth>,
    /// SHA-256(session token) → (expiry ms, record generation minted under)
    pub sessions: dashmap::DashMap<String, (u128, u64)>,
    /// Serializes session snapshot+write so a stale persist cannot
    /// resurrect a logged-out/evicted session after restart.
    sessions_io: std::sync::Mutex<()>,
    /// Bumped on every password-record change (rotation, external
    /// reset adoption). Login captures it before verifying and the
    /// mint rechecks it under `sessions_io`, so a login verified
    /// against the old password can never mint a session that
    /// survives the rotation that raced it.
    record_generation: std::sync::atomic::AtomicU64,
    /// true when dashboard login is required (always, post-bootstrap)
    pub login_enabled: bool,
    record_data_dir: Option<std::path::PathBuf>,
    login_lockout: std::sync::Mutex<LoginLockout>,
    /// failed password re-confirmations (sensitive settings changes):
    /// (count, window start). One global counter: re-confirmation already
    /// requires a live session, so the guesser is a hijacked session, and
    /// locking the gate briefly costs the operator one wait.
    reconfirm_failures: std::sync::Mutex<(u32, u128)>,
    /// Corrupt/unreadable auth record at boot: login is locked (random
    /// unknown password), the corrupt bytes were quarantined, and only
    /// `reset-password` / env password recovers. Never CHANGEME.
    /// Cleared when recovery actually happens (env password at boot,
    /// an external reset picked up from disk, a password change) —
    /// a stale error kept login at 503 forever after the operator
    /// had already fixed it.
    load_error: std::sync::Mutex<Option<String>>,
    /// Revisable by a restore reload / external reset adoption:
    /// a boot-time persist failure must not block password
    /// changes forever after the document is repaired.
    write_blocked: std::sync::Mutex<bool>,
    /// Retained `OMNIROUTE_ADMIN_PASSWORD` pin: boot re-pins on
    /// every restart, so a restore reload must re-pin too —
    /// otherwise a complete restore deleting (or replacing) the
    /// auth record downgrades login to CHANGEME / the restored
    /// password until the next restart (Eli BLOCK6 B1).
    admin_password_env: Option<String>,
    read_only: bool,
    /// Concurrent PBKDF2 verifications admitted; excess gets 429 instead
    /// of saturating every async worker.
    verify_in_flight: std::sync::atomic::AtomicUsize,
    normalized_cache: std::sync::Mutex<Option<(String, String, bool)>>,
    record_stamp: std::sync::Mutex<Option<(u128, u64)>>,
}

/// Releases one shared verify-cap slot on drop, panic included.
pub struct VerifyGuard<'a>(&'a std::sync::atomic::AtomicUsize);

impl Drop for VerifyGuard<'_> {
    fn drop(&mut self) {
        let mut cur = self.0.load(std::sync::atomic::Ordering::SeqCst);
        loop {
            match self.0.compare_exchange_weak(
                cur,
                cur.saturating_sub(1),
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }
}

impl AuthStore {
    /// Bootstrap: `OMNIROUTE_ADMIN_PASSWORD` env wins; otherwise the default
    /// password is "CHANGEME" until changed. The hash persists to
    /// `$DATA_DIR/dashboard-auth.json`.
    pub fn new(data_dir: &std::path::Path, admin_password_env: Option<String>) -> Self {
        Self::new_inner(data_dir, admin_password_env, false)
    }

    /// Read-only bootstrap (MCP stdio): never creates/quarantines/rewrites
    /// the auth record. Missing record reads as the CHANGEME default in
    /// memory only; corrupt reads as locked.
    pub fn new_read_only(data_dir: &std::path::Path) -> Self {
        Self::new_inner(data_dir, None, true)
    }

    fn new_inner(
        data_dir: &std::path::Path,
        admin_password_env: Option<String>,
        read_only: bool,
    ) -> Self {
        let path = data_dir.join("dashboard-auth.json");
        if !read_only {
            if let Err(error) = crate::ensure_private_dir(data_dir) {
                tracing::warn!(%error, "failed to ensure private data dir");
            }
        }
        let mut load_error: Option<String> = None;
        let mut write_blocked = false;
        let mut corrupt = false;
        let existing = match crate::read_regular_file_to_string(&path) {
            Ok(t) => match serde_json::from_str::<DashboardAuth>(&t)
                .map_err(|e| e.to_string())
                .and_then(|rec| rec.validate().map(|()| rec))
            {
                Ok(rec) => Some(rec.normalized()),
                Err(e) => {
                    corrupt = true;
                    load_error = Some(format!(
                        "dashboard-auth.json is corrupt ({e}); dashboard login is locked until `omniroute reset-password`"
                    ));
                    None
                }
            },
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                corrupt = true;
                load_error = Some(format!(
                    "dashboard-auth.json cannot be read ({e}); dashboard login is locked until `omniroute reset-password` (or OMNIROUTE_ADMIN_PASSWORD is set)"
                ));
                None
            }
            Err(_) => {
                // Missing main record but a quarantined corrupt one
                // beside it: the locked replacement never landed
                // (write failure) or the main file was deleted.
                // Fail closed instead of resurrecting CHANGEME.
                let quarantined = std::fs::read_dir(data_dir)
                    .map(|entries| {
                        entries.flatten().any(|e| {
                            e.file_name()
                                .to_string_lossy()
                                .starts_with("dashboard-auth.json.corrupt-")
                        })
                    })
                    .unwrap_or(false);
                if quarantined {
                    corrupt = true;
                    load_error = Some(
                        "dashboard-auth.json is missing beside a quarantined corrupt record; dashboard login is locked until `omniroute reset-password`"
                            .to_string(),
                    );
                }
                None
            }
        };
        if corrupt && !read_only {
            match crate::quarantine_corrupt_file(&path) {
                Ok(q) => {
                    tracing::error!(path = %path.display(), quarantined = %q.display(),
                        "dashboard-auth.json corrupt; quarantined, login locked (no CHANGEME resurrection)");
                    eprintln!("[DASHBOARD] ERROR: {} is corrupt; quarantined to {}; login locked until `omniroute reset-password`", path.display(), q.display());
                }
                Err(e) => {
                    // Could not move it: never overwrite the corrupt bytes.
                    write_blocked = true;
                    tracing::error!(path = %path.display(), error = %e,
                        "dashboard-auth.json corrupt and quarantine failed; writes blocked");
                }
            }
        }
        let env_password = admin_password_env.filter(|p| !p.is_empty());
        let mut using_default = false;
        let admin_password_env = env_password.clone();
        // Change-gated: an unchanged env password reuses the stored
        // record instead of a fresh salt + rewrite on every boot.
        // (Verification costs the same PBKDF2 run as hashing; the
        // saving is the disk write and salt churn, not the KDF.) A
        // changed env password still wins immediately.
        let mut record_unchanged = false;
        let env_password_present = env_password.is_some();
        let record = match env_password {
            Some(pw) => match existing {
                Some(rec) if rec.verify_password(&pw) && !rec.needs_kdf_upgrade() => {
                    record_unchanged = true;
                    Some(rec)
                }
                _ => Some(hashed(&pw)),
            },
            None => {
                record_unchanged = existing.is_some();
                existing
            }
        };
        let record = match record {
            Some(r) => r,
            None if corrupt => {
                // Fail closed: an unguessable random password, persisted
                // (when quarantine freed the path) so the next boot does
                // not fall through to CHANGEME on a missing file.
                hashed(&random_hex(64))
            }
            None => {
                using_default = true;
                hashed(CHANGEME)
            }
        };
        // The record holds the admin password hash — same rule as the other
        // credential stores: never world-readable, not even briefly.
        // Skipped when unchanged (no salt churn), read-only, or the
        // corrupt bytes could not be quarantined (never overwrite them).
        if !record_unchanged && !read_only && !write_blocked {
            if let Err(e) = crate::write_secret_file(
                &path,
                &serde_json::to_string_pretty(&record).unwrap_or_default(),
            ) {
                // The in-memory record still works this boot, but
                // a restart reverts to whatever is on disk. Block
                // further record writes so change-password fails
                // honestly instead of layering on a broken store;
                // the corrupt case stays locked via load_error and
                // the quarantine marker above.
                write_blocked = true;
                tracing::error!(path = %path.display(), error = %e,
                    "failed to persist dashboard auth record; password will not survive restart");
                eprintln!(
                    "[DASHBOARD] ERROR: failed to persist {}: {e}",
                    path.display()
                );
            }
        }
        if env_password_present {
            // The env password is a working credential: the corrupt
            // record it replaced must not keep login locked at 503.
            load_error = None;
        }
        if record.is_redacted_placeholder() && load_error.is_none() {
            load_error = Some(
                "dashboard password is a redacted-backup placeholder; login is locked until `omniroute reset-password` or OMNIROUTE_ADMIN_PASSWORD is set"
                    .to_string(),
            );
            if !read_only {
                eprintln!("[DASHBOARD] ERROR: dashboard password is a redacted-backup placeholder; login locked until `omniroute reset-password`");
            }
        }
        if using_default && !read_only {
            eprintln!(
                "[DASHBOARD] default admin password is \"CHANGEME\" — change it at /dashboard (Settings) or via OMNIROUTE_ADMIN_PASSWORD + restart"
            );
        }
        let sessions = dashmap::DashMap::new();
        if !read_only && load_error.is_none() && record_unchanged {
            if let Ok(text) =
                crate::read_regular_file_to_string(&data_dir.join("dashboard-sessions.json"))
            {
                if text.len() > 64 * 1024 {
                    crate::quarantine_corrupt_state(
                        &data_dir.join("dashboard-sessions.json"),
                        "dashboard sessions document exceeds 64KiB",
                    );
                } else {
                    match serde_json::from_str::<serde_json::Value>(&text) {
                        Ok(doc) if doc.is_object() => {
                        // Bound to the password record: an offline
                        // reset/env change evicts persisted sessions.
                        if doc.get("record").and_then(|v| v.as_str())
                            == Some(session_record_binding(&record).as_str())
                        {
                            let now = now_ms();
                            let cap = now + 7 * 24 * 3600 * 1000;
                            let mut entries: Vec<(String, u128)> = doc
                                .get("sessions")
                                .and_then(|v| v.as_object())
                                .map(|m| {
                                    m.iter()
                                        .filter_map(|(k, v)| {
                                            v.as_u64().map(|e| (k.clone(), (e as u128).min(cap)))
                                        })
                                        .filter(|(_, e)| *e > now)
                                        .collect()
                                })
                                .unwrap_or_default();
                            entries.sort_by_key(|(_, e)| std::cmp::Reverse(*e));
                            for (key, expiry) in entries.into_iter().take(64) {
                                sessions.insert(key, (expiry, 0));
                            }
                        }
                        }
                        _ => {
                            crate::quarantine_corrupt_state(
                                &data_dir.join("dashboard-sessions.json"),
                                "dashboard sessions document is not a JSON object",
                            );
                        }
                    }
                }
            }
        }
        Self {
            record: RwLock::new(record),
            sessions,
            login_enabled: true,
            sessions_io: std::sync::Mutex::new(()),
            record_generation: std::sync::atomic::AtomicU64::new(0),
            record_data_dir: Some(data_dir.to_path_buf()),
            login_lockout: std::sync::Mutex::new(LoginLockout::default()),
            reconfirm_failures: std::sync::Mutex::new((0, 0)),
            load_error: std::sync::Mutex::new(load_error),
            write_blocked: std::sync::Mutex::new(write_blocked),
            admin_password_env,
            read_only,
            verify_in_flight: std::sync::atomic::AtomicUsize::new(0),
            normalized_cache: std::sync::Mutex::new(None),
            record_stamp: std::sync::Mutex::new(None),
        }
    }

    pub fn load_error(&self) -> Option<String> {
        self.load_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn write_blocked(&self) -> bool {
        *self.write_blocked.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_write_blocked(&self, blocked: bool) {
        *self.write_blocked.lock().unwrap_or_else(|e| e.into_inner()) = blocked;
    }

    /// Current password-record generation. Capture BEFORE checking
    /// a session or verifying a password proof, then recheck at
    /// apply time: any rotation/reset in between moves it.
    pub fn record_generation(&self) -> u64 {
        self.record_generation
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Does the on-disk record still match `cache`? An external
    /// reset that no request has adopted yet does not move the
    /// generation, so proof rechecks must look at disk too, or a
    /// stale proof overwrites/rides past operator recovery.
    /// Missing disk record is only legitimate read-only or
    /// write-blocked (boot could not persist); anything else
    /// unreadable/unparseable/mismatched is a changed record.
    fn disk_record_matches(&self, cache: &DashboardAuth) -> bool {
        let Some(dir) = &self.record_data_dir else {
            return true;
        };
        match crate::read_regular_file_to_string(&dir.join("dashboard-auth.json")) {
            Ok(t) => serde_json::from_str::<DashboardAuth>(&t)
                .ok()
                .filter(|rec| rec.validate().is_ok())
                .map(|rec| rec.normalized())
                .is_some_and(|fresh| {
                    cache.salt == fresh.salt
                        && cache.password_sha256 == fresh.password_sha256
                        && cache.kdf == fresh.kdf
                        && cache.kdf_iterations == fresh.kdf_iterations
                }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.read_only || self.write_blocked()
            }
            Err(_) => false,
        }
    }

    /// Run `apply` inside the restore writer gate: the choke
    /// every auth/vault writer crosses, so a restore, password
    /// change, or force-lock composite cannot interleave with
    /// it. Reentrant for the thread already holding the gate.
    pub fn with_writer_gate<T>(&self, apply: impl FnOnce() -> T) -> T {
        let _writer_gate = crate::server::backup::restore_writer_gate();
        apply()
    }

    /// Run `apply` only if a session+password proof captured at
    /// `generation` is still current, holding the locks that make
    /// the check and the apply atomic against rotation (record
    /// write lock), external-reset adoption (same), and session
    /// revocation (sessions_io). The writer gate is taken first
    /// (Eli BLOCK7): a proof checked before a restore or a
    /// password-change/force-lock composite must be rechecked
    /// after that gated section, never applied across it — a
    /// stale session re-unlocking the vault after the force-lock
    /// is exactly that crossing. `None` means the proof went
    /// stale and `apply` never ran.
    pub fn apply_with_current_proof<T>(
        &self,
        session: &str,
        generation: u64,
        apply: impl FnOnce() -> T,
    ) -> Option<T> {
        let _writer_gate = crate::server::backup::restore_writer_gate();
        let _io = self.sessions_io.lock().unwrap_or_else(|e| e.into_inner());
        let record = self.record.read().unwrap_or_else(|e| e.into_inner());
        if self.record_generation() != generation || !self.disk_record_matches(&record) {
            return None;
        }
        let now = now_ms();
        let current = match self.sessions.get(&session_key(session)) {
            Some(entry) => entry.0 > now && entry.1 == generation,
            None => false,
        };
        // DashMap ref dropped above; `apply` must not call back
        // into auth/session surfaces (sessions_io is held).
        if current {
            Some(apply())
        } else {
            None
        }
    }

    /// Is a session+password proof captured at `generation` still
    /// current? The check half of [`Self::apply_with_current_proof`]
    /// for gated writers that hold the writer gate themselves
    /// across recheck+write (Eli BLOCK8 credential-proof choke):
    /// every in-process revoker (restore reload, rotation, logout,
    /// adoption) crosses that gate, so a current verdict under it
    /// cannot be revoked before the writer lands. The on-disk
    /// record is checked too, so an unadopted external reset
    /// refuses even when its mtime+len stamp would fool
    /// `session_valid`'s fast path.
    pub fn proof_current(&self, session: &str, generation: u64) -> bool {
        let _io = self.sessions_io.lock().unwrap_or_else(|e| e.into_inner());
        let record = self.record.read().unwrap_or_else(|e| e.into_inner());
        if self.record_generation() != generation || !self.disk_record_matches(&record) {
            return false;
        }
        let now = now_ms();
        match self.sessions.get(&session_key(session)) {
            Some(entry) => entry.0 > now && entry.1 == generation,
            None => false,
        }
    }

    fn clear_load_error(&self) {
        *self.load_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Admit one password verification, bounding concurrent PBKDF2 work.
    /// Returns false when saturated; the caller answers 429.
    fn try_begin_verify(&self) -> bool {
        use std::sync::atomic::Ordering;
        let mut cur = self.verify_in_flight.load(Ordering::SeqCst);
        loop {
            if cur >= 4 {
                return false;
            }
            match self.verify_in_flight.compare_exchange(
                cur,
                cur + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return true,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Sole admission API for the shared verify cap: the slot is
    /// released on drop, panic included. The manual begin/end pairing
    /// this replaced leaked a slot on any panic between the pair (four
    /// leaks saturated the cap permanently, refusing every login,
    /// settings reconfirm, and change-password until restart) and a
    /// stray extra end could steal another holder's slot.
    pub fn try_begin_verify_guard(&self) -> Option<VerifyGuard<'_>> {
        self.try_begin_verify()
            .then(|| VerifyGuard(&self.verify_in_flight))
    }

    /// Fresh record: prefer what is on disk (so `omniroute reset-password`, or a
    /// manual edit, takes effect without restarting), fall back to the cache.
    fn current_record(&self) -> DashboardAuth {
        if let Some(dir) = &self.record_data_dir {
            let path = dir.join("dashboard-auth.json");
            // Stamp check first: session_valid calls this per request, and
            // re-reading+parsing the file each time is disk IO on the hot
            // path. mtime+len change on any external reset/restore.
            let stamp = std::fs::metadata(&path).ok().map(|m| {
                (
                    m.modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos())
                        .unwrap_or(0),
                    m.len(),
                )
            });
            if stamp.is_some()
                && *self.record_stamp.lock().unwrap_or_else(|e| e.into_inner()) == stamp
            {
                return self.record.read().unwrap_or_else(|e| e.into_inner()).clone();
            }
            if let Ok(t) = crate::read_regular_file_to_string(&path) {
                if let Some(rec) = serde_json::from_str::<DashboardAuth>(&t)
                    .ok()
                    .filter(|rec| rec.validate().is_ok())
                {
                    let rec = {
                        let mut cache = self
                            .normalized_cache
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        match &*cache {
                            Some((salt, hash, is_default))
                                if *salt == rec.salt && *hash == rec.password_sha256 =>
                            {
                                let mut rec = rec;
                                rec.default_password = *is_default;
                                rec
                            }
                            _ => {
                                let rec = rec.normalized();
                                *cache = Some((
                                    rec.salt.clone(),
                                    rec.password_sha256.clone(),
                                    rec.default_password,
                                ));
                                rec
                            }
                        }
                    };
                    // Adoption is an auth writer (Eli BLOCK7): it
                    // bumps the generation and evicts sessions, so
                    // it crosses the restore writer gate like every
                    // other writer. Ungated, a login/session check
                    // landing between a restore's auth-document
                    // write and its reload adopted the restored
                    // record first — the reload then captured the
                    // already-moved generation and left the vault
                    // unlocked, and under an env pin the restored
                    // password verified until the reload re-pinned.
                    // Gated, adoption either completes before the
                    // restore's gated section or waits it out and
                    // re-reads the reloaded (re-pinned) record.
                    // The unchanged-record fast path stays ungated:
                    // it writes nothing. No lock is held while
                    // waiting on the gate.
                    let differs = {
                        let cache = self.record.read().unwrap_or_else(|e| e.into_inner());
                        cache.salt != rec.salt
                            || cache.password_sha256 != rec.password_sha256
                            || cache.kdf != rec.kdf
                            || cache.kdf_iterations != rec.kdf_iterations
                    };
                    let _writer_gate = if differs {
                        Some(crate::server::backup::restore_writer_gate())
                    } else {
                        None
                    };
                    // Adopt atomically under the write lock,
                    // re-reading disk there: the snapshot above can
                    // be stale against a rotation that landed
                    // mid-read (publishing it would resurrect the
                    // old password), and a duplicate adoption of
                    // the same reset must not clear sessions minted
                    // under the adopted record.
                    let adopted = {
                        let mut cache = self.record.write().unwrap_or_else(|e| e.into_inner());
                        let fresh = crate::read_regular_file_to_string(&path)
                            .ok()
                            .and_then(|t| serde_json::from_str::<DashboardAuth>(&t).ok())
                            .filter(|rec| rec.validate().is_ok())
                            .map(|rec| rec.normalized());
                        match fresh {
                            Some(fresh)
                                if cache.salt != fresh.salt
                                    || cache.password_sha256 != fresh.password_sha256
                                    || cache.kdf != fresh.kdf
                                    || cache.kdf_iterations != fresh.kdf_iterations =>
                            {
                                *cache = fresh.clone();
                                self.record_generation
                                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                Some(fresh)
                            }
                            _ => None,
                        }
                    };
                    if let Some(rec) = adopted {
                        // The password changed outside this process
                        // (`omniroute reset-password`, a restore, a
                        // manual edit): sessions minted under the
                        // old record must not survive it, or a reset
                        // would not evict a hijacked session. Sessions
                        // minted after adoption (current generation)
                        // stay.
                        let generation = self
                            .record_generation
                            .load(std::sync::atomic::Ordering::SeqCst);
                        let _guard = self.sessions_io.lock().unwrap_or_else(|e| e.into_inner());
                        self.sessions.retain(|_, (_, gen)| *gen == generation);
                        // A failed write leaves the stale file bound
                        // to the old record; restart evicts it on
                        // binding mismatch, so nothing resurrects.
                        if let Err(error) = self.persist_sessions_locked() {
                            tracing::warn!(%error, "failed to persist dashboard sessions after external password change");
                        }
                        drop(_guard);
                        if !rec.is_redacted_placeholder() {
                            // Recovery landed on disk: login is no
                            // longer locked, so the boot-time 503
                            // must stop, and a stale boot-time
                            // write block must not outlive the
                            // repaired document.
                            self.clear_load_error();
                            if !self.read_only {
                                self.set_write_blocked(false);
                            }
                        }
                        // Stamp from inside the gate: the
                        // pre-gate stamp may describe a record a
                        // restore has since replaced.
                        *self.record_stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                            std::fs::metadata(&path).ok().map(|m| {
                                (
                                    m.modified()
                                        .ok()
                                        .and_then(|t| {
                                            t.duration_since(std::time::UNIX_EPOCH).ok()
                                        })
                                        .map(|d| d.as_nanos())
                                        .unwrap_or(0),
                                    m.len(),
                                )
                            });
                        return rec;
                    }
                    if _writer_gate.is_some() {
                        // Waited out a gated section and the
                        // reload already adopted (or re-pinned)
                        // the record: the pre-gate snapshot is
                        // exactly the restored record that must
                        // not verify, so answer from the cache.
                        *self.record_stamp.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        return self
                            .record
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                    }
                    *self.record_stamp.lock().unwrap_or_else(|e| e.into_inner()) = stamp;
                    return rec;
                }
            }
        }
        self.record
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn is_default_password(&self) -> bool {
        self.current_record().is_default()
    }

    /// Reload the password record after a backup restore / sqlite
    /// import, mirroring boot semantics for every on-disk state,
    /// including the `OMNIROUTE_ADMIN_PASSWORD` pin (Eli BLOCK6
    /// B1): the pin wins over a restored, absent, corrupt, or
    /// placeholder record immediately, exactly as boot re-pins —
    /// never a CHANGEME/restored-password downgrade until restart.
    ///
    /// - present + valid, no pin: adopted (sessions minted under
    ///   a different record evicted by `current_record`); the
    ///   stamp cache is cleared first so a restored file that
    ///   happens to share mtime+len with its predecessor is
    ///   still read. A valid adoption also clears a stale
    ///   boot-time write_blocked.
    /// - absent, no pin (a complete restore deleted the
    ///   document): login falls back to the loopback-only
    ///   CHANGEME default exactly as a fresh boot would, or
    ///   stays locked when a quarantined corrupt record sits
    ///   beside the missing file (boot's fail-closed rule). The
    ///   fallback record is persisted, as boot persists it; if
    ///   that persist fails, login locks with a load error
    ///   instead of running an unpersisted CHANGEME warn-only.
    /// - present + invalid / unreadable, no pin: locked with a
    ///   load error, never the stale cached record.
    pub fn reload_after_restore(&self) {
        // Writer gate at the choke (Eli BLOCK7): restore callers
        // already hold it across write+reload (reentrant here),
        // but adoption must never run ungated from any caller —
        // a login adopting the restored record first is the
        // vault-unlocked / env-pin window.
        let _writer_gate = crate::server::backup::restore_writer_gate();
        let Some(dir) = &self.record_data_dir else {
            return;
        };
        let path = dir.join("dashboard-auth.json");
        let pin = self.admin_password_env.clone();
        match crate::read_regular_file_to_string(&path) {
            Ok(text) => {
                match serde_json::from_str::<DashboardAuth>(&text)
                    .map_err(|e| e.to_string())
                    .and_then(|rec| rec.validate().map(|()| rec))
                {
                    Ok(rec) => {
                        if let Some(pin) = &pin {
                            if rec.verify_password(pin) && !rec.needs_kdf_upgrade() {
                                // Already the pinned record: adopt
                                // as usual (no generation move when
                                // unchanged, so sessions/vault stay).
                                *self.record_stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                                    None;
                                let _ = self.current_record();
                                self.clear_load_error();
                                if !self.read_only {
                                    self.set_write_blocked(false);
                                }
                            } else {
                                self.adopt_restored_record(hashed(pin), None, true);
                            }
                            return;
                        }
                        *self.record_stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                            None;
                        let _ = self.current_record();
                        if rec.is_redacted_placeholder() {
                            *self.load_error.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(
                                    "dashboard password is a redacted-backup placeholder; login is locked until `omniroute reset-password` or OMNIROUTE_ADMIN_PASSWORD is set"
                                        .to_string(),
                                );
                        } else {
                            self.clear_load_error();
                        }
                        if !self.read_only {
                            self.set_write_blocked(false);
                        }
                    }
                    Err(e) => {
                        // Quarantine the corrupt bytes first, as
                        // boot does; only a freed path may receive
                        // the replacement record.
                        let persist = !self.read_only
                            && crate::quarantine_corrupt_file(&path).is_ok();
                        if !persist && !self.read_only {
                            self.set_write_blocked(true);
                        }
                        if let Some(pin) = &pin {
                            // Boot: env password is a working
                            // credential, login is not locked.
                            self.adopt_restored_record(hashed(pin), None, persist);
                        } else {
                            self.adopt_locked_record(
                                format!(
                                    "dashboard-auth.json is corrupt ({e}); dashboard login is locked until `omniroute reset-password`"
                                ),
                                persist,
                            );
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(pin) = &pin {
                    // Pin beats both the CHANGEME fallback and
                    // the quarantine-marker lock, as at boot.
                    self.adopt_restored_record(hashed(pin), None, true);
                    return;
                }
                let quarantined = std::fs::read_dir(dir)
                    .map(|entries| {
                        entries.flatten().any(|entry| {
                            entry
                                .file_name()
                                .to_string_lossy()
                                .starts_with("dashboard-auth.json.corrupt-")
                        })
                    })
                    .unwrap_or(false);
                if quarantined {
                    // Boot leaves this state unpersisted (the
                    // quarantine marker is the lock); mirror it.
                    self.adopt_locked_record(
                        "dashboard-auth.json is missing beside a quarantined corrupt record; dashboard login is locked until `omniroute reset-password`"
                            .to_string(),
                        false,
                    );
                } else {
                    self.adopt_restored_record(hashed(CHANGEME), None, true);
                }
            }
            Err(e) => {
                if let Some(pin) = &pin {
                    let persist = !self.read_only
                        && crate::quarantine_corrupt_file(&path).is_ok();
                    if !persist && !self.read_only {
                        self.set_write_blocked(true);
                    }
                    self.adopt_restored_record(hashed(pin), None, persist);
                } else {
                    self.set_write_blocked(true);
                    self.adopt_locked_record(
                        format!(
                            "dashboard-auth.json cannot be read ({e}); dashboard login is locked until `omniroute reset-password` (or OMNIROUTE_ADMIN_PASSWORD is set)"
                        ),
                        false,
                    );
                }
            }
        }
    }

    /// Locked fallback: unguessable record + load error, sessions
    /// evicted. Persisted like boot's corrupt-record replacement
    /// so a restart does not fall through to CHANGEME.
    fn adopt_locked_record(&self, load_error: String, persist: bool) {
        self.adopt_restored_record(hashed(&random_hex(64)), Some(load_error), persist);
    }

    fn adopt_restored_record(
        &self,
        record: DashboardAuth,
        load_error: Option<String>,
        persist: bool,
    ) {
        let Some(dir) = &self.record_data_dir else {
            return;
        };
        let mut load_error = load_error;
        if persist && !self.read_only {
            // Attempt even when a stale boot verdict says
            // write-blocked: the caller only asks to persist
            // onto a path the restore/quarantine freed, and a
            // successful write is exactly what clears the block.
            match crate::write_secret_file(
                &dir.join("dashboard-auth.json"),
                &serde_json::to_string_pretty(&record).unwrap_or_default(),
            ) {
                Ok(()) => self.set_write_blocked(false),
                Err(e) => {
                    self.set_write_blocked(true);
                    tracing::error!(error = %e,
                        "failed to persist dashboard auth record after restore reload");
                    eprintln!(
                        "[DASHBOARD] ERROR: failed to persist dashboard auth record after restore: {e}"
                    );
                    if record.is_default() && load_error.is_none() {
                        // Never run an unpersisted CHANGEME
                        // fallback warn-only: login locks with a
                        // named error until the record can land
                        // (reload again, reset-password, or pin).
                        load_error = Some(format!(
                            "dashboard-auth.json is absent and the CHANGEME fallback record could not be persisted ({e}); dashboard login is locked until the data directory is writable and the gateway restarts, or `omniroute reset-password` is run"
                        ));
                    }
                }
            }
        }
        {
            let mut cache = self.record.write().unwrap_or_else(|e| e.into_inner());
            *cache = record;
            self.record_generation
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        *self.record_stamp.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.load_error.lock().unwrap_or_else(|e| e.into_inner()) = load_error;
        // Every session was minted under the pre-restore record.
        let generation = self.record_generation();
        let _guard = self.sessions_io.lock().unwrap_or_else(|e| e.into_inner());
        self.sessions.retain(|_, (_, gen)| *gen == generation);
        if let Err(error) = self.persist_sessions_locked() {
            tracing::warn!(%error, "failed to persist dashboard sessions after restore reload");
        }
    }

    pub fn is_redacted_placeholder_password(&self) -> bool {
        self.current_record().is_redacted_placeholder()
    }

    pub fn verify(&self, password: &str) -> bool {
        let rec = self.current_record();
        self.verify_record(&rec, password)
    }

    /// Verify against one captured record. A legacy/weak-KDF record
    /// upgrades in place now that the plaintext is at hand, so the
    /// weak hash leaves disk; persisted sessions rebind to the
    /// upgraded record (same password, new salt) instead of being
    /// evicted on the next restart by the binding mismatch.
    fn verify_record(&self, rec: &DashboardAuth, password: &str) -> bool {
        if !rec.verify_password(password) {
            return false;
        }
        // Restore writer gate (Eli BLOCK6 B2, BLOCK7): an upgrade
        // write landing between a restore's snapshot/file-write
        // and its reload would be overwritten by (or resurrect
        // over) the restored record. Skip it while a restore is
        // gated; the next login after the restore upgrades
        // instead. The gate is *held* across the recheck+write,
        // not just probed: check-then-act let a restore start
        // between the probe and the write and the upgrade then
        // resurrect the old password over the restored record.
        // Try-form, so a login never blocks on a restore for a
        // best-effort upgrade; the held-probe first keeps the
        // restore thread itself (reentrant try would succeed)
        // from upgrading the record it is replacing. The
        // cache/disk rechecks below run inside the gate.
        if rec.needs_kdf_upgrade() && !self.read_only && !self.write_blocked() {
            if crate::server::backup::restore_writer_gate_held() {
                return true;
            }
            let Some(_writer_gate) =
                crate::server::backup::try_restore_writer_gate()
            else {
                return true;
            };
            let upgraded = hashed(password);
            // Hold the record lock across disk+cache update: otherwise a
            // concurrent current_record() sees disk != cache, treats our
            // own upgrade as an external reset, and clears all sessions.
            let mut cache = self.record.write().unwrap_or_else(|e| e.into_inner());
            if cache.password_sha256 != rec.password_sha256 || cache.salt != rec.salt {
                return true; // another verify already upgraded/changed it
            }
            if !self.disk_record_matches(&cache) {
                // Unadopted external reset on disk: never overwrite
                // operator recovery with an upgrade of the old record.
                return true;
            }
            if let Some(dir) = &self.record_data_dir {
                if let Err(e) = crate::write_secret_file(
                    &dir.join("dashboard-auth.json"),
                    &serde_json::to_string_pretty(&upgraded).unwrap_or_default(),
                ) {
                    // Keep the legacy record in cache too: publishing
                    // the upgrade would make current_record() treat
                    // the disk legacy record as an external reset
                    // and clear every session.
                    tracing::warn!(error = %e,
                        "failed to persist PBKDF2-upgraded dashboard auth record");
                    return true;
                }
            }
            *cache = upgraded;
            drop(cache);
            // Rebind persisted sessions to the upgraded record. A
            // failed write leaves the old binding on disk; restart
            // then evicts (safe), never resurrects.
            if let Err(error) = self.persist_sessions() {
                tracing::warn!(%error, "failed to rebind dashboard sessions after KDF upgrade");
            }
        }
        true
    }

    /// Change the admin password and persist the hash.
    ///
    /// Every existing session except `keep_session` (the one performing the
    /// change) is revoked: rotating the password is the recovery move for a
    /// leaked session, so the leaked token must die with the old password
    /// instead of living out its 7-day TTL. The keeper is promoted to the
    /// new generation so the persist filter keeps it: without the
    /// promotion it survived in memory but was silently omitted from
    /// the sessions file and died on restart with degraded=false.
    ///
    /// `expected_generation` is the record generation captured
    /// before the caller checked the session / verified the
    /// current password. It is rechecked here under the record
    /// write lock, with `sessions_io` held across the whole
    /// publish+bump+retain+persist, so a proof captured before an
    /// operator-recovery rotation (or a keeper logout/expiry)
    /// cannot re-rotate the password afterwards.
    pub fn change_password(
        &self,
        new_password: &str,
        keep_session: Option<&str>,
        expected_generation: u64,
    ) -> Result<bool, ChangePasswordError> {
        let rec = hashed(new_password);
        // Restore writer gate (Eli BLOCK6 B2): a rotation landing
        // between a restore's pre-restore snapshot and its reload
        // would be silently overwritten by the restored record
        // (or resurrect over it). Block until the gated section
        // finishes; the generation recheck below then refuses a
        // proof captured before the restore moved the record.
        // Hashing happens before the gate so PBKDF2 does not hold
        // up a restore queued behind this change.
        let _writer_gate = crate::server::backup::restore_writer_gate();
        // sessions_io first, then the record lock: the established
        // order (persist_sessions_locked takes record read under
        // sessions_io), and it makes keeper check + publish +
        // retain atomic against logout and mint.
        let _io = self.sessions_io.lock().unwrap_or_else(|e| e.into_inner());
        // Same lock discipline as the KDF upgrade: disk and cache move
        // together so current_record() cannot mistake this for an
        // external reset and clear the keeper session too.
        let mut cache = self.record.write().unwrap_or_else(|e| e.into_inner());
        if self.record_generation() != expected_generation
            || !self.disk_record_matches(&cache)
        {
            return Err(ChangePasswordError::Stale);
        }
        if let Some(keeper) = keep_session {
            let now = now_ms();
            match self.sessions.get(&session_key(keeper)) {
                Some(entry) if entry.0 > now && entry.1 == expected_generation => {}
                _ => return Err(ChangePasswordError::Stale),
            }
        }
        // Persist first, publish second: a failed write must be a
        // failed change (old password still works), never a false
        // success that a restart silently reverts.
        if self.write_blocked() || self.read_only {
            return Err(ChangePasswordError::Persist(
                "auth store is write-blocked/read-only; password not changed".into(),
            ));
        }
        if let Some(dir) = &self.record_data_dir {
            crate::write_secret_file(
                &dir.join("dashboard-auth.json"),
                &serde_json::to_string_pretty(&rec).unwrap_or_default(),
            )
            .map_err(|e| {
                ChangePasswordError::Persist(format!(
                    "failed to persist changed dashboard password: {e}"
                ))
            })?;
        }
        *cache = rec;
        // Invalidate any login still verifying against the old
        // record before releasing the record lock: its mint
        // rechecks the generation under sessions_io and refuses.
        let generation = self
            .record_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        // Retain/promote before dropping the record write lock,
        // so adoption cannot bump between publish and promotion;
        // drop it before persist (which takes the record read lock).
        let keeper_key = keep_session.map(session_key);
        self.sessions.retain(|token, entry| {
            if keeper_key.as_deref() == Some(token.as_str()) {
                entry.1 = generation;
                true
            } else {
                entry.1 == generation
            }
        });
        drop(cache);
        self.clear_load_error();
        let degraded = if let Err(e) = self.persist_sessions_locked() {
            // The password is changed and the stale sessions file is
            // bound to the old record, so a restart evicts it rather
            // than resurrecting revoked sessions. Only the keeper
            // session's persistence is degraded; reporting failure
            // here would skip the handler's vault lock and admin-key
            // revocation, which must still run.
            tracing::error!(error = %e, "failed to persist sessions after password change; keeper session may not survive restart");
            eprintln!("[DASHBOARD] ERROR: failed to persist dashboard sessions after password change: {e}");
            true
        } else {
            false
        };
        Ok(degraded)
    }

    /// Seconds until login may be retried for this identity, or
    /// None when allowed now. Read-only peek; the login handler
    /// uses `reserve_login_attempt`, which checks and counts in
    /// one atomic step.
    pub fn login_retry_after(&self, ip: std::net::IpAddr, now_ms: u128) -> Option<u64> {
        self.login_retry_after_exempt(ip, now_ms, false)
    }

    pub fn login_retry_after_exempt(
        &self,
        ip: std::net::IpAddr,
        now_ms: u128,
        direct_loopback: bool,
    ) -> Option<u64> {
        self.login_retry_after_identity(LoginIdentity::from(ip), now_ms, direct_loopback)
    }

    fn login_retry_after_identity(
        &self,
        identity: LoginIdentity,
        now_ms: u128,
        direct_loopback: bool,
    ) -> Option<u64> {
        let lockout = self.login_lockout.lock().unwrap_or_else(|e| e.into_inner());
        Self::retry_after_locked(&lockout, identity, now_ms, direct_loopback)
    }

    fn retry_after_locked(
        lockout: &LoginLockout,
        identity: LoginIdentity,
        now_ms: u128,
        direct_loopback: bool,
    ) -> Option<u64> {
        if direct_loopback {
            return None;
        }
        let mut retry: Option<u128> = None;
        if !direct_loopback
            && lockout.global.0 >= LOGIN_GLOBAL_MAX_FAILS
            && now_ms.saturating_sub(lockout.global.1) < LOGIN_WINDOW_MS
        {
            retry = Some(LOGIN_WINDOW_MS - now_ms.saturating_sub(lockout.global.1));
        }
        if let Some(entry) = lockout.attempts.get(&identity) {
            if entry.0 >= LOGIN_MAX_FAILS
                && now_ms.saturating_sub(entry.1) < LOGIN_WINDOW_MS
            {
                let wait = LOGIN_WINDOW_MS - now_ms.saturating_sub(entry.1);
                retry = Some(retry.map_or(wait, |r| r.max(wait)));
            }
        }
        retry.map(|wait| (wait.div_ceil(1000).max(1)) as u64)
    }

    /// Atomically admit one login attempt: refuse with retry-after
    /// seconds when the identity or the global bucket is locked,
    /// otherwise count the attempt provisionally as a failure
    /// *before* the password is verified. A parallel burst can
    /// therefore never overshoot the threshold while verifications
    /// are in flight. The caller settles the reservation exactly
    /// once: success clears the identity (`record_successful_login_identity`),
    /// a verified failure keeps the count, and an attempt that
    /// never reached verification (locked auth record, verifier
    /// saturation) refunds it (`release_login_attempt`).
    pub fn reserve_login_attempt(
        &self,
        identity: LoginIdentity,
        now_ms: u128,
        direct_loopback: bool,
    ) -> Result<(), u64> {
        let mut lockout = self.login_lockout.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(retry) = Self::retry_after_locked(&lockout, identity, now_ms, direct_loopback) {
            return Err(retry);
        }
        Self::count_failure_locked(&mut lockout, identity, now_ms, direct_loopback);
        Ok(())
    }

    fn count_failure_locked(
        lockout: &mut LoginLockout,
        identity: LoginIdentity,
        now_ms: u128,
        direct_loopback: bool,
    ) {
        if direct_loopback {
            return;
        }
        if !direct_loopback {
            if now_ms.saturating_sub(lockout.global.1) > LOGIN_WINDOW_MS {
                lockout.global = (0, now_ms);
            }
            lockout.global.0 = lockout.global.0.saturating_add(1);
            if lockout.global.0 == 1 || lockout.global.0 == LOGIN_GLOBAL_MAX_FAILS {
                lockout.global.1 = now_ms;
            }
        }
        // Bound the map: an attacker rotating source addresses must
        // not grow it without limit. Entries whose window has
        // passed carry no lock.
        lockout
            .attempts
            .retain(|_, (_, start)| now_ms.saturating_sub(*start) <= LOGIN_WINDOW_MS);
        const MAX_TRACKED_IDENTITIES: usize = 4096;
        if lockout.attempts.len() >= MAX_TRACKED_IDENTITIES
            && !lockout.attempts.contains_key(&identity)
        {
            if let Some(victim) = lockout
                .attempts
                .iter()
                .min_by_key(|(_, (_, start))| *start)
                .map(|(addr, _)| *addr)
            {
                lockout.attempts.remove(&victim);
            }
        }
        let entry = lockout.attempts.entry(identity).or_insert((0, now_ms));
        if now_ms.saturating_sub(entry.1) > LOGIN_WINDOW_MS {
            *entry = (0, now_ms);
        }
        entry.0 = entry.0.saturating_add(1);
        if entry.0 == 1 || entry.0 == LOGIN_MAX_FAILS {
            // The lock runs a full window from the failure that
            // tripped it, not from the first failure of the burst.
            entry.1 = now_ms;
        }
    }

    /// Refund a reserved attempt that never reached password
    /// verification, restoring both counters to their prior values.
    pub fn release_login_attempt(&self, identity: LoginIdentity, direct_loopback: bool) {
        let mut lockout = self.login_lockout.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = lockout.attempts.get_mut(&identity) {
            entry.0 = entry.0.saturating_sub(1);
            if entry.0 == 0 {
                lockout.attempts.remove(&identity);
            }
        }
        if !direct_loopback {
            lockout.global.0 = lockout.global.0.saturating_sub(1);
        }
    }

    pub fn login_allowed(&self, ip: std::net::IpAddr, now_ms: u128) -> bool {
        self.login_retry_after_identity(LoginIdentity::from(ip), now_ms, ip.is_loopback())
            .is_none()
    }

    /// Password re-confirmation allowed? Same shape as the login lockout:
    /// 5 wrong confirmations within 15 minutes lock the gate for 15
    /// minutes from the tripping failure.
    pub fn reconfirm_allowed(&self, now_ms: u128) -> bool {
        self.reconfirm_retry_after(now_ms).is_none()
    }

    /// Seconds until password re-confirmation is admitted again, so
    /// the 429 body can name the wait (clients that ignore the
    /// `Retry-After` header otherwise retry blindly).
    pub fn reconfirm_retry_after(&self, now_ms: u128) -> Option<u64> {
        const WINDOW_MS: u128 = 15 * 60 * 1000;
        const MAX_FAILS: u32 = 5;
        let failures = self
            .reconfirm_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if failures.0 >= MAX_FAILS && now_ms.saturating_sub(failures.1) < WINDOW_MS {
            let wait = WINDOW_MS - now_ms.saturating_sub(failures.1);
            Some((wait.div_ceil(1000).max(1)) as u64)
        } else {
            None
        }
    }

    pub fn record_failed_reconfirm(&self, now_ms: u128) {
        const WINDOW_MS: u128 = 15 * 60 * 1000;
        const MAX_FAILS: u32 = 5;
        let mut failures = self
            .reconfirm_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if now_ms.saturating_sub(failures.1) > WINDOW_MS {
            *failures = (0, now_ms);
        }
        failures.0 = failures.0.saturating_add(1);
        if failures.0 == 1 || failures.0 == MAX_FAILS {
            failures.1 = now_ms;
        }
    }

    pub fn record_successful_reconfirm(&self) {
        let mut failures = self
            .reconfirm_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *failures = (0, 0);
    }

    /// Record a failed login attempt for `ip` (non-reserving path,
    /// kept for tests and callers that already verified).
    pub fn record_failed_login(&self, ip: std::net::IpAddr, now_ms: u128) {
        let mut lockout = self.login_lockout.lock().unwrap_or_else(|e| e.into_inner());
        Self::count_failure_locked(&mut lockout, LoginIdentity::from(ip), now_ms, false);
    }

    /// A successful login clears the failure counter for `ip`.
    pub fn record_successful_login(&self, ip: std::net::IpAddr) {
        self.record_successful_login_identity(LoginIdentity::from(ip), ip.is_loopback());
    }

    /// Settle a reserved attempt that verified: the identity's
    /// counter clears (fat-fingering then succeeding is not a
    /// lockout in waiting) and the provisional global count is
    /// refunded, while earlier failures stay in the global bucket.
    pub fn record_successful_login_identity(
        &self,
        identity: LoginIdentity,
        direct_loopback: bool,
    ) {
        let mut lockout = self.login_lockout.lock().unwrap_or_else(|e| e.into_inner());
        lockout.attempts.remove(&identity);
        if !direct_loopback {
            lockout.global.0 = lockout.global.0.saturating_sub(1);
        }
    }

    pub fn login(&self, password: &str) -> Option<String> {
        self.login_result(password).ok().flatten()
    }

    /// Login with the failure modes kept apart: `Ok(None)` is a bad
    /// password, `Err` is a session that could not be persisted
    /// (the handler answers 500 and refunds the lockout reservation
    /// instead of counting a correct password as a failure).
    ///
    /// The record generation is captured before verification and
    /// rechecked at mint under `sessions_io`: a password rotation
    /// or external reset landing mid-verify revokes the mint, and
    /// the password is re-verified against the fresh record, so an
    /// old-password login can never persist a session under the
    /// new record's binding.
    pub fn login_result(&self, password: &str) -> Result<Option<String>, String> {
        for _ in 0..3 {
            // Generation first: capturing it after the record
            // would let a rotation landing between the two reads
            // pair the old record with the new generation, and the
            // mint check would pass under the new binding.
            let generation = self
                .record_generation
                .load(std::sync::atomic::Ordering::SeqCst);
            let rec = self.current_record();
            if !self.verify_record(&rec, password) {
                return Ok(None);
            }
            match self.mint_session(Some(generation))? {
                Some(token) => return Ok(Some(token)),
                None => continue, // record changed mid-verify; re-verify fresh
            }
        }
        // Rotations kept landing mid-verify: not a bad password,
        // so Err (500 + lockout refund), never a counted failure.
        Err("password record kept changing during login; try again".into())
    }

    pub fn new_session(&self) -> String {
        match self.mint_session(None) {
            Ok(Some(token)) => token,
            // Test/helper path: a token that could not be persisted
            // is removed again, so it fails loudly as invalid
            // instead of silently dying on restart. The login
            // handler uses login_result and propagates the error.
            Ok(None) => unreachable!("unconditional mint always mints"),
            Err(e) => {
                tracing::error!(error = %e, "failed to persist minted dashboard session");
                format!("sess_{}", random_hex(32))
            }
        }
    }

    /// Mint under `sessions_io` so insert+persist is atomic against
    /// revocation (logout, rotation retain, external-reset clear):
    /// a revocation either lands first and the generation check
    /// refuses, or lands after and removes the minted token.
    /// `Ok(None)` means the generation moved; `Err` means the
    /// session could not be persisted and was removed again.
    fn mint_session(&self, generation: Option<u64>) -> Result<Option<String>, String> {
        // Writer gate before sessions_io (Eli BLOCK7, the
        // established order): a mint persisting the sessions
        // document mid-restore could land over the restored
        // sessions or bind a pre-restore login to the restored
        // record. Gated, the generation recheck below runs
        // after any restore/password change and refuses a
        // stale mint; login then re-verifies fresh.
        let _writer_gate = crate::server::backup::restore_writer_gate();
        let _guard = self.sessions_io.lock().unwrap_or_else(|e| e.into_inner());
        // Unconditional mints capture the generation at check time
        // and retry bounded if it moves mid-mint, so they never
        // hand out an old-tag token the persist filter excluded.
        for _ in 0..3 {
            let tag = generation.unwrap_or_else(|| self.record_generation());
            if self.record_generation() != tag {
                // Conditional mint: the proof went stale, refuse.
                // Unconditional mint captured `tag` itself, so a
                // bump landing between capture and check is not a
                // refusal — retry with a fresh capture (bounded by
                // the loop), never Ok(None): new_session treats
                // that as unreachable.
                if generation.is_some() {
                    return Ok(None);
                }
                continue;
            }
            let now = now_ms();
            // Bounded: a login loop must not grow sessions without limit.
            // Expired entries purge only under cap pressure, so minting is
            // not a full-map scan in the common case.
            const MAX_SESSIONS: usize = 64;
            if self.sessions.len() >= MAX_SESSIONS {
                self.sessions.retain(|_, (exp, _)| *exp > now);
            }
            while self.sessions.len() >= MAX_SESSIONS {
                let Some(oldest) = self
                    .sessions
                    .iter()
                    .min_by_key(|e| e.value().0)
                    .map(|e| e.key().clone())
                else {
                    break;
                };
                self.sessions.remove(&oldest);
            }
            let token = format!("sess_{}", random_hex(32));
            let expiry = now + 7 * 24 * 3600 * 1000;
            // Tag the CHECKED generation, never a reload: a rotation
            // bump landing between the check above and this insert
            // must not retag an old-password token as new-generation,
            // or the rotation's retain and the persist filter would
            // both keep it.
            self.sessions.insert(session_key(&token), (expiry, tag));
            let persisted = self.persist_sessions_locked();
            match self.finish_mint(token, tag, persisted) {
                Ok(Some(token)) => return Ok(Some(token)),
                Ok(None) if generation.is_some() => return Ok(None),
                Ok(None) => continue,
                Err(e) => return Err(e),
            }
        }
        Err("password record kept changing during session mint; try again".into())
    }

    /// Post-persist mint verdict, caller holds `sessions_io`.
    /// `Ok(None)` means the generation moved during the mint: the
    /// token was verified against the old password, so it is
    /// removed (and dropped from the file) whatever the persist
    /// outcome was, and login re-verifies fresh.
    fn finish_mint(
        &self,
        token: String,
        tag: u64,
        persisted: Result<PersistOutcome, String>,
    ) -> Result<Option<String>, String> {
        if self.record_generation() != tag {
            self.sessions.remove(&session_key(&token));
            if let Err(error) = self.persist_sessions_locked() {
                tracing::warn!(%error, "failed to persist dashboard sessions after mint rollback");
            }
            return Ok(None);
        }
        match persisted {
            Ok(PersistOutcome::Written | PersistOutcome::Skipped) => Ok(Some(token)),
            Ok(PersistOutcome::DeletedFallback) => {
                // The stale file is gone (revocation-safe), but this
                // token was never persisted: refuse rather than hand
                // out a session that silently dies on restart.
                self.sessions.remove(&session_key(&token));
                Err("failed to persist dashboard session".into())
            }
            Err(e) => {
                self.sessions.remove(&session_key(&token));
                Err(e)
            }
        }
    }

    /// Flush the current session snapshot durably (logout retry
    /// with no token presented still proves revocation durable).
    pub fn flush_sessions(&self) -> Result<(), String> {
        self.persist_sessions()
    }

    fn persist_sessions(&self) -> Result<(), String> {
        // Gated entry point (Eli BLOCK7); the `_locked` form
        // assumes the caller already crossed the gate
        // (change_password, adoption, reload, mint, logout).
        let _writer_gate = crate::server::backup::restore_writer_gate();
        let _guard = self.sessions_io.lock().unwrap_or_else(|e| e.into_inner());
        self.persist_sessions_locked().map(|_| ())
    }

    /// Snapshot+write, caller holds `sessions_io`. On write failure
    /// the stale file is deleted instead: a missing file resurrects
    /// nothing, at the cost of other sessions' restart persistence
    /// (safe direction). Only when the delete also fails is the
    /// revocation not durable, and that error propagates.
    fn persist_sessions_locked(&self) -> Result<PersistOutcome, String> {
        if self.read_only {
            return Ok(PersistOutcome::Skipped);
        }
        let Some(dir) = &self.record_data_dir else {
            return Ok(PersistOutcome::Skipped);
        };
        let now = now_ms();
        self.sessions.retain(|_, (exp, _)| *exp > now);
        // Binding, generation, and snapshot are captured together
        // under the record read lock: a rotation publishing
        // mid-persist must not bind pre-rotation sessions to the
        // new record (they would resurrect on restart if the
        // rotation's own persist then failed). Sessions minted
        // under an older generation are revocation-pending and
        // never enter the file.
        let (binding, generation) = {
            let record = self.record.read().unwrap_or_else(|e| e.into_inner());
            (
                session_record_binding(&record),
                self.record_generation
                    .load(std::sync::atomic::Ordering::SeqCst),
            )
        };
        let map: std::collections::HashMap<String, u128> = self
            .sessions
            .iter()
            .filter(|e| e.value().1 == generation)
            .map(|e| (e.key().clone(), e.value().0))
            .collect();
        let doc = serde_json::json!({
            "record": binding,
            "sessions": map,
        });
        let path = dir.join("dashboard-sessions.json");
        match crate::write_secret_file(&path, &serde_json::to_string(&doc).unwrap_or_default()) {
            Ok(()) => Ok(PersistOutcome::Written),
            Err(write_err) => {
                let deleted = match std::fs::remove_file(&path) {
                    Ok(()) => true,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                    // An empty directory planted at the path blocks
                    // the rename; removing it restores durability.
                    Err(_) => std::fs::remove_dir(&path).is_ok(),
                };
                if deleted {
                    tracing::error!(error = %write_err, "failed to persist dashboard sessions; stale file deleted so revocation stays durable");
                    eprintln!("[DASHBOARD] ERROR: failed to persist dashboard sessions ({write_err}); stale file deleted");
                    Ok(PersistOutcome::DeletedFallback)
                } else {
                    tracing::error!(error = %write_err, "failed to persist dashboard sessions and could not delete the stale file; revocation may not survive restart");
                    eprintln!(
                        "[DASHBOARD] ERROR: failed to persist dashboard sessions: {write_err}"
                    );
                    Err(format!("failed to persist dashboard sessions: {write_err}"))
                }
            }
        }
    }

    /// Revoke one session durably. `Err` means the in-memory
    /// revocation stands but a restart could resurrect the token
    /// from the stale file; the caller must not report success.
    pub fn logout(&self, token: &str) -> Result<(), String> {
        // Gated like mint (Eli BLOCK7): the persist must not
        // land a pre-restore session snapshot over the restored
        // sessions document.
        let _writer_gate = crate::server::backup::restore_writer_gate();
        let _guard = self.sessions_io.lock().unwrap_or_else(|e| e.into_inner());
        self.sessions.remove(&session_key(token));
        self.persist_sessions_locked().map(|_| ())
    }

    /// Session valid? O(1): the old retain-every-check made each
    /// authenticated request scan every live session. Expired entries
    /// are purged on insert (cap pressure) and on password change.
    pub fn session_valid(&self, token: &str) -> bool {
        // Freshness: an external reset/restore must evict live sessions
        // immediately, not whenever some other endpoint happens to call
        // current_record(). current_record clears sessions on change.
        let _ = self.current_record();
        let now = now_ms();
        let generation = self.record_generation();
        let key = session_key(token);
        // Generation must match too: adoption/rotation bumps it
        // before the retain lands, and a revoked token must not
        // authenticate in that window. Legitimate sessions always
        // match (boot gen 0, keeper promoted, upgrade no bump).
        let state = match self.sessions.get(&key) {
            Some(entry) if entry.0 > now && entry.1 == generation => 2,
            Some(entry) if entry.0 <= now => 1,
            Some(_) => 0,
            None => 0,
        };
        if state == 1 {
            self.sessions.remove(&key);
        }
        state == 2
    }
}

/// API-key store backed by `$DATA_DIR/api-keys.json` (parity: /api/keys CRUD).
pub struct ApiKeyStore {
    keys: RwLock<Vec<ApiKeyEntry>>,
    path: std::path::PathBuf,
    /// Serializes snapshot writes and orders them by generation, so a
    /// throttled `touch` snapshot taken before a revoke can never land
    /// after it and resurrect the revoked key on disk.
    persist_state: std::sync::Mutex<PersistState>,
    generation: std::sync::atomic::AtomicU64,
    last_touch_persist_attempt_ms: std::sync::atomic::AtomicU64,
    last_spend_persist_attempt_ms: std::sync::atomic::AtomicU64,
    /// Keys were ever configured (file existed, entries loaded, or a key
    /// was created this run). Inference is open only when never
    /// configured: disabling/revoking every key must not reopen it, and
    /// a corrupt file counts as configured (fail closed).
    ever_configured: std::sync::atomic::AtomicBool,
    health: crate::StoreHealth,
    read_only: bool,
    /// In-flight spend reservations per key id (USD). Admission reserves
    /// the estimated maximum so a concurrent burst cannot all pass a cap
    /// none of them has been charged for yet.
    spend_reservations: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, f64>>>,
    /// Key ids with a rotate in flight or just completed. Parallel
    /// rotates each mint a secret but only the last persists as
    /// valid, so every earlier caller walks away holding a dead
    /// secret it believes is live. The in-flight set alone missed
    /// sequentialised racers: each arrived after the previous
    /// finished, minted again, and invalidated the prior winner.
    /// A short completion grace window makes those losers 409.
    rotate_in_flight: std::sync::Mutex<
        std::collections::HashMap<String, Option<std::time::Instant>>,
    >,
}

/// Why a rotate did not happen.
#[derive(Debug)]
pub enum RotateError {
    /// Another rotate of the same key is in flight (HTTP 409).
    Conflict,
    /// Persistence failed; the old secret is still live (HTTP 500).
    Persist(String),
}

/// RAII spend reservation: dropping releases the held amount. Settlement
/// is the ordinary `record_spend` at log time; the reservation only
/// bridges admission -> settlement.
#[derive(Debug)]
pub struct SpendReservation {
    reservations: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, f64>>>,
    key_id: String,
    amount_usd: f64,
}

impl Drop for SpendReservation {
    fn drop(&mut self) {
        let mut reservations = self
            .reservations
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(held) = reservations.get_mut(&self.key_id) {
            *held = (*held - self.amount_usd).max(0.0);
            if *held == 0.0 {
                reservations.remove(&self.key_id);
            }
        }
    }
}

#[derive(Default)]
struct PersistState {
    persisted_generation: u64,
}

/// `touch` (last-used / request counter) is bookkeeping, not a credential
/// change: rewriting and fsyncing the whole secret file on every
/// authenticated request made the hot path pay disk IO and widened the
/// lost-update window. Counters persist at most this often; a crash loses
/// at most one window of counts, never a key.
const TOUCH_PERSIST_INTERVAL_MS: u64 = 30_000;

/// Canonical form of a provider id for allow-list matching: trimmed,
/// lowercased, trailing `/*`/`/` stripped, free-lane alias folded to
/// the canonical lane provider.
pub fn canonical_provider_id(provider: &str) -> String {
    let p = provider.trim().to_ascii_lowercase();
    let p = p
        .strip_suffix("/*")
        .or_else(|| p.strip_suffix('/'))
        .unwrap_or(&p)
        .to_string();
    if crate::opencode_free::is_free_lane_provider(&p) {
        crate::opencode_free::CANONICAL_LANE_PROVIDER.to_string()
    } else {
        p
    }
}

/// Normalize a provider allow list for storage: canonical ids, sorted,
/// deduped, empties dropped. `*` is kept verbatim (admits all).
pub fn normalize_allowed_providers(list: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = list
        .iter()
        .map(|p| {
            if p.trim() == "*" {
                "*".to_string()
            } else {
                canonical_provider_id(p)
            }
        })
        .filter(|p| !p.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The free lane answers to two provider names for the same upstream and
/// catalogue (`opencode` and `opencode-zen`). An allow entry may name either
/// spelling, so matching compares the canonical one — otherwise a key could
/// list a model, see it in the picker, and still be refused at request time.
fn canonical_lane(model: &str) -> String {
    match model.strip_prefix("opencode-zen/") {
        Some(rest) => format!("{}/{rest}", crate::opencode_free::CANONICAL_LANE_PROVIDER),
        None => model.to_string(),
    }
}

impl ApiKeyStore {
    pub fn new(data_dir: &std::path::Path) -> Self {
        Self::new_inner(data_dir, false)
    }

    pub fn new_read_only(data_dir: &std::path::Path) -> Self {
        Self::new_inner(data_dir, true)
    }

    fn new_inner(data_dir: &std::path::Path, read_only: bool) -> Self {
        let path = data_dir.join("api-keys.json");
        let marker_path = data_dir.join("api-keys.ever-configured");
        let marker_present = marker_path.exists();
        let mut load_error: Option<String> = None;
        let mut write_blocked = false;
        let mut ever_configured = false;
        let mut keys: Vec<ApiKeyEntry> = match crate::read_regular_file_to_string(&path) {
            Ok(t) => {
                ever_configured = true;
                // Per-entry salvage: one malformed record must not nuke
                // every key (and must never read as "no keys = open").
                match serde_json::from_str::<serde_json::Value>(&t) {
                    Ok(serde_json::Value::Array(rows)) => {
                        let mut kept = Vec::new();
                        let mut dropped = 0usize;
                        let mut seen_ids = std::collections::HashSet::new();
                        let mut seen_keys = std::collections::HashSet::new();
                        for row in rows {
                            match serde_json::from_value::<ApiKeyEntry>(row) {
                                Ok(entry)
                                    if !entry.id.trim().is_empty()
                                        && !entry.key.trim().is_empty()
                                        && seen_ids.insert(entry.id.clone())
                                        && seen_keys.insert(entry.key.clone()) =>
                                {
                                    kept.push(entry)
                                }
                                _ => dropped += 1,
                            }
                        }
                        if dropped > 0 {
                            load_error = Some(format!(
                                "api-keys.json had {dropped} invalid/duplicate record(s); salvaged {} key(s), original quarantined",
                                kept.len()
                            ));
                            if !read_only {
                                match crate::quarantine_corrupt_file(&path) {
                                    Ok(q) => {
                                        let payload = serde_json::to_string_pretty(&kept)
                                            .map_err(|e| e.to_string())
                                            .and_then(|text| {
                                                crate::write_secret_file(&path, &text)
                                                    .map_err(|e| e.to_string())
                                            });
                                        if let Err(e) = payload {
                                            write_blocked = true;
                                            load_error = Some(format!(
                                                "api-keys.json had {dropped} invalid/duplicate record(s); salvaged {} key(s) in memory, original quarantined to {}, but persisting the salvaged keys failed ({e}); writes blocked",
                                                kept.len(),
                                                q.display()
                                            ));
                                            tracing::error!(error = %e, "api-keys salvage persist failed; writes blocked");
                                        }
                                    }
                                    Err(e) => {
                                        write_blocked = true;
                                        tracing::error!(error = %e, "api-keys quarantine failed; writes blocked");
                                    }
                                }
                            } else {
                                write_blocked = true;
                            }
                        }
                        kept
                    }
                    Ok(_) => {
                        load_error = Some(
                            "api-keys.json is not a JSON array; inference is closed until keys are recreated or the file is repaired"
                                .to_string(),
                        );
                        if !read_only {
                            if let Err(e) = crate::quarantine_corrupt_file(&path) {
                                write_blocked = true;
                                tracing::error!(error = %e, "api-keys quarantine failed; writes blocked");
                            }
                        } else {
                            write_blocked = true;
                        }
                        Vec::new()
                    }
                    Err(e) => {
                        load_error = Some(format!(
                            "api-keys.json is corrupt ({e}); inference is closed until keys are recreated or the file is repaired"
                        ));
                        if !read_only {
                            match crate::quarantine_corrupt_file(&path) {
                                Ok(q) => eprintln!(
                                    "[SECURITY] ERROR: {} is corrupt ({e}); quarantined to {}; inference closed",
                                    path.display(),
                                    q.display()
                                ),
                                Err(qe) => {
                                    write_blocked = true;
                                    tracing::error!(error = %qe, "api-keys quarantine failed; writes blocked");
                                }
                            }
                        } else {
                            write_blocked = true;
                        }
                        Vec::new()
                    }
                }
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                ever_configured = true;
                write_blocked = true;
                load_error = Some(format!(
                    "api-keys.json cannot be read ({e}); inference is closed and key writes are blocked"
                ));
                Vec::new()
            }
            Err(_) => Vec::new(),
        };
        if !keys.is_empty() || marker_present {
            ever_configured = true;
        }
        if ever_configured && !marker_present && !read_only {
            if let Err(error) = crate::write_secret_file(&marker_path, "1\n") {
                tracing::warn!(%error, "failed to write api-keys ever-configured marker");
            }
        }
        let mut normalized = false;
        for entry in keys.iter_mut() {
            let providers = normalize_allowed_providers(entry.allowed_providers.clone());
            if providers != entry.allowed_providers {
                entry.allowed_providers = providers;
                normalized = true;
            }
            if entry.model_access_mode.is_empty() {
                // Pre-scoping legacy record: missing mode means "all".
                entry.model_access_mode = "all".to_string();
                normalized = true;
            } else if entry.model_access_mode != "all" && entry.model_access_mode != "restricted" {
                // Unknown mode must fail closed, not normalize to "all":
                // restrict to nothing until the operator fixes the scope.
                tracing::warn!(
                    key_id = %entry.id,
                    mode = %entry.model_access_mode,
                    "api key had an unknown model_access_mode; restricting it"
                );
                entry.model_access_mode = "restricted".to_string();
                entry.allowed_models.clear();
                entry.allowed_combos.clear();
                normalized = true;
            }
        }
        if normalized && !read_only && !write_blocked {
            // Never let boot normalization drop unknown/future fields.
            const KNOWN: &[&str] = &[
                "id", "name", "key", "model_access_mode", "allowed_models",
                "allowed_combos", "allowed_providers", "role", "enabled",
                "no_log", "allow_usage_command", "usage_limit_enabled",
                "daily_usage_limit_usd", "weekly_usage_limit_usd",
                "chaos_mode_enabled", "key_type", "expires_at_ms", "cost_usd",
                "daily_spent_usd", "weekly_spent_usd", "spend_day",
                "spend_week", "unpriced_requests", "created_at_ms",
                "last_used_at_ms", "total_requests",
            ];
            if crate::unknown_array_record_fields(&path, KNOWN, None).is_empty() {
                Self::write_normalized(&path, &keys);
            }
        }
        Self {
            keys: RwLock::new(keys),
            path,
            persist_state: std::sync::Mutex::new(PersistState::default()),
            generation: std::sync::atomic::AtomicU64::new(0),
            last_touch_persist_attempt_ms: std::sync::atomic::AtomicU64::new(0),
            last_spend_persist_attempt_ms: std::sync::atomic::AtomicU64::new(0),
            ever_configured: std::sync::atomic::AtomicBool::new(ever_configured),
            health: crate::StoreHealth::new(load_error, write_blocked),
            read_only,
            spend_reservations: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            rotate_in_flight: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    pub fn ever_configured(&self) -> bool {
        self.ever_configured
            .load(std::sync::atomic::Ordering::SeqCst)
            || !self.list().is_empty()
    }

    pub fn load_error(&self) -> Option<String> {
        self.health.load_error()
    }

    /// Reload from disk after a backup restore, so restored keys are
    /// active immediately and a later mutation cannot overwrite the
    /// restore with stale in-memory state.
    pub fn reload(&self) {
        // Invalidate snapshots taken before the reload: an
        // in-flight flush holding pre-restore keys must find its
        // generation already persisted and drop it.
        let generation = self
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        self.persist_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .persisted_generation = generation;
        match crate::read_regular_file_to_string(&self.path) {
            Ok(text) => {
                match serde_json::from_str::<Vec<ApiKeyEntry>>(&text) {
                    Ok(mut keys) => {
                    for entry in keys.iter_mut() {
                        entry.allowed_providers =
                            normalize_allowed_providers(entry.allowed_providers.clone());
                        if entry.model_access_mode.is_empty() {
                            entry.model_access_mode = "all".to_string();
                        } else if entry.model_access_mode != "all"
                            && entry.model_access_mode != "restricted"
                        {
                            entry.model_access_mode = "restricted".to_string();
                            entry.allowed_models.clear();
                            entry.allowed_combos.clear();
                        }
                        if entry.key.contains("****") {
                            entry.enabled = false;
                        }
                    }
                    if !keys.is_empty() {
                        self.ever_configured
                            .store(true, std::sync::atomic::Ordering::SeqCst);
                        if !self.read_only {
                            if let Some(dir) = self.path.parent() {
                                if let Err(error) = crate::write_secret_file(
                                    &dir.join("api-keys.ever-configured"),
                                    "1\n",
                                ) {
                                    tracing::warn!(%error,
                                        "failed to write api-keys ever-configured marker");
                                }
                            }
                        }
                    } else {
                        // Empty restored key list: ever-configured
                        // follows the restored marker file, not the
                        // pre-restore live flag.
                        let marker = self
                            .path
                            .parent()
                            .map(|dir| dir.join("api-keys.ever-configured").exists())
                            .unwrap_or(false);
                        self.ever_configured
                            .store(marker, std::sync::atomic::Ordering::SeqCst);
                    }
                    *self.keys.write().unwrap_or_else(|e| e.into_inner()) = keys;
                    if !self.read_only {
                        self.health.clear_after_reload();
                    }
                    }
                    Err(e) => self.health.block_after_reload(format!(
                        "api-keys.json is corrupt ({e}); writes blocked"
                    )),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *self.keys.write().unwrap_or_else(|e| e.into_inner()) = Vec::new();
                let marker = self
                    .path
                    .parent()
                    .map(|dir| dir.join("api-keys.ever-configured").exists())
                    .unwrap_or(false);
                self.ever_configured
                    .store(marker, std::sync::atomic::Ordering::SeqCst);
                if !self.read_only {
                    self.health.clear_after_reload();
                }
            }
            Err(e) => self.health.block_after_reload(format!(
                "api-keys.json cannot be read ({e}); writes blocked"
            )),
        }
    }

    /// Write one snapshot, unless a newer generation already reached disk.
    fn persist_snapshot(&self, keys: &[ApiKeyEntry], generation: u64) -> Result<(), String> {
        // Health gate at the choke point, not only in `mutate`:
        // `touch`/`record_spend` persist snapshots directly, and
        // ungated they overwrote a corrupt document a reload had
        // write-blocked (or wrote from a read-only store) with the
        // in-memory keys.
        if self.read_only {
            return Err(format!(
                "persist blocked: {}",
                self.health
                    .load_error()
                    .unwrap_or_else(|| "api key store is read-only".to_string())
            ));
        }
        self.health
            .check_persist("api key store is read-only")
            .map_err(|e| format!("persist blocked: {e}"))?;
        // Unknown/future key fields on disk would be dropped by
        // this rewrite; refuse instead (GAP6 G2). Checked before
        // the generation gate so a flush cannot slip past either.
        const KNOWN: &[&str] = &[
            "id", "name", "key", "model_access_mode", "allowed_models",
            "allowed_combos", "allowed_providers", "role", "enabled",
            "no_log", "allow_usage_command", "usage_limit_enabled",
            "daily_usage_limit_usd", "weekly_usage_limit_usd",
            "chaos_mode_enabled", "key_type", "expires_at_ms", "cost_usd",
            "daily_spent_usd", "weekly_spent_usd", "spend_day",
            "spend_week", "unpriced_requests", "created_at_ms",
            "last_used_at_ms", "total_requests",
        ];
        let unknown = crate::unknown_array_record_fields(&self.path, KNOWN, None);
        if !unknown.is_empty() {
            return Err(crate::unknown_fields_persist_error(
                "api-keys.json",
                &unknown,
            ));
        }
        let mut state = self
            .persist_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // A snapshot older than what is on disk must never land: it may
        // predate a revoke/create that already persisted.
        if generation <= state.persisted_generation {
            return Ok(());
        }
        let text = serde_json::to_string_pretty(keys)
            .map_err(|e| format!("failed to serialize api keys: {e}"))?;
        crate::write_secret_file(&self.path, &text)
            .map_err(|e| format!("failed to persist api keys to {}: {e}", self.path.display()))?;
        state.persisted_generation = generation;
        Ok(())
    }

    /// Apply one credential mutation and persist it before reporting
    /// success.
    ///
    /// The write lock is held across mutate+persist: the old
    /// clone-persist-swap shape let two concurrent mutations (or a `touch`
    /// racing a revoke) each persist their own snapshot, and whichever
    /// swapped last silently dropped the other's change — a created key
    /// could vanish, a revoked key could come back. Holding the lock makes
    /// mutations linearizable; they are rare management writes, and readers
    /// only wait out one fsync. On a persist error the in-memory change is
    /// rolled back and the caller gets the error instead of a false
    /// success that a restart would undo.
    fn mutate<T>(
        &self,
        apply: impl FnOnce(&mut Vec<ApiKeyEntry>) -> Option<T>,
    ) -> Result<Option<T>, String> {
        if self.read_only {
            return Err(format!(
                "persist blocked: {}",
                self.health
                    .load_error()
                    .unwrap_or_else(|| "api key store is read-only".to_string())
            ));
        }
        self.health
            .check_persist("api key store is read-only")
            .map_err(|e| format!("persist blocked: {e}"))?;
        // Writer gate across mutate+persist: a credential change
        // racing a restore + reload must apply to the restored
        // keys, never persist a pre-restore snapshot over them.
        let _writer_gate = crate::server::backup::restore_writer_gate();
        let mut keys = self.keys.write().unwrap_or_else(|e| e.into_inner());
        let backup = keys.clone();
        let Some(out) = apply(&mut keys) else {
            return Ok(None);
        };
        if !keys.is_empty() {
            if let Some(dir) = self.path.parent() {
                crate::write_secret_file(&dir.join("api-keys.ever-configured"), "1\n")
                    .map_err(|e| format!("could not persist ever-configured marker: {e}"))?;
            }
        }
        let generation = self
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        if let Err(e) = self.persist_snapshot(&keys, generation) {
            *keys = backup;
            return Err(e);
        }
        if !keys.is_empty() {
            self.ever_configured
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(Some(out))
    }

    /// Persist pending `touch` counters now (shutdown / tests).
    pub fn flush(&self) -> Result<(), String> {
        if self.health.write_blocked() || self.read_only {
            return Ok(());
        }
        let _writer_gate = crate::server::backup::restore_writer_gate();
        let keys = self.list();
        let generation = self.generation.load(std::sync::atomic::Ordering::SeqCst);
        self.persist_snapshot(&keys, generation)
    }

    /// One-time normalization of pre-scoping key files (see `new`).
    fn write_normalized(path: &std::path::Path, keys: &[ApiKeyEntry]) {
        if let Err(e) = crate::write_secret_file(
            path,
            &serde_json::to_string_pretty(keys).unwrap_or_default(),
        ) {
            tracing::warn!(path = %path.display(), error = %e,
                "failed to rewrite normalized api keys; disk still carries the old shape");
        }
    }

    pub fn list(&self) -> Vec<ApiKeyEntry> {
        self.keys.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Create a key; returns the entry with its full secret (shown once).
    /// Field parity with the original `createKeySchema` (keys.ts).
    /// Best-effort wrapper for tests and internal seeding; management
    /// handlers use [`Self::try_create`] so a persist failure is a 500,
    /// not a key that vanishes on restart.
    #[allow(clippy::too_many_arguments)]
    pub fn create(
        &self,
        name: &str,
        role: &str,
        model_access_mode: Option<&str>,
        allowed_models: Vec<String>,
        allowed_combos: Vec<String>,
        no_log: bool,
        allow_usage_command: bool,
        usage_limit_enabled: bool,
        daily_usage_limit_usd: Option<f64>,
        weekly_usage_limit_usd: Option<f64>,
        chaos_mode_enabled: bool,
        expires_at_ms: Option<u128>,
    ) -> ApiKeyEntry {
        self.try_create(
            name,
            role,
            model_access_mode,
            allowed_models,
            allowed_combos,
            no_log,
            allow_usage_command,
            usage_limit_enabled,
            daily_usage_limit_usd,
            weekly_usage_limit_usd,
            chaos_mode_enabled,
            expires_at_ms,
        )
        .unwrap_or_else(|e| panic!("api key create failed to persist: {e}"))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn try_create(
        &self,
        name: &str,
        role: &str,
        model_access_mode: Option<&str>,
        allowed_models: Vec<String>,
        allowed_combos: Vec<String>,
        no_log: bool,
        allow_usage_command: bool,
        usage_limit_enabled: bool,
        daily_usage_limit_usd: Option<f64>,
        weekly_usage_limit_usd: Option<f64>,
        chaos_mode_enabled: bool,
        expires_at_ms: Option<u128>,
    ) -> Result<ApiKeyEntry, String> {
        self.try_create_scoped(
            name,
            role,
            model_access_mode,
            allowed_models,
            allowed_combos,
            Vec::new(),
            no_log,
            allow_usage_command,
            usage_limit_enabled,
            daily_usage_limit_usd,
            weekly_usage_limit_usd,
            chaos_mode_enabled,
            expires_at_ms,
        )
    }

    /// [`Self::try_create`] plus a provider allow list (empty = all).
    #[allow(clippy::too_many_arguments)]
    pub fn try_create_scoped(
        &self,
        name: &str,
        role: &str,
        model_access_mode: Option<&str>,
        allowed_models: Vec<String>,
        allowed_combos: Vec<String>,
        allowed_providers: Vec<String>,
        no_log: bool,
        allow_usage_command: bool,
        _usage_limit_enabled: bool,
        daily_usage_limit_usd: Option<f64>,
        weekly_usage_limit_usd: Option<f64>,
        chaos_mode_enabled: bool,
        expires_at_ms: Option<u128>,
    ) -> Result<ApiKeyEntry, String> {
        let mut entry = ApiKeyEntry {
            id: format!("key_{}", random_hex(16)),
            name: if name.is_empty() { "default".into() } else { name.to_string() },
            key: format!("sk-or-{}", random_hex(32)),
            model_access_mode: model_access_mode.unwrap_or("all").into(),
            allowed_models,
            allowed_combos,
            allowed_providers: normalize_allowed_providers(allowed_providers),
            role: if role == "admin" { "admin".into() } else { "default".into() },
            enabled: true,
            no_log,
            allow_usage_command,
            usage_limit_enabled: usage_limit_enabled_marker(daily_usage_limit_usd, weekly_usage_limit_usd),
            daily_usage_limit_usd,
            weekly_usage_limit_usd,
            chaos_mode_enabled,
            key_type: if role == "admin" {
                "admin".into()
            } else if model_access_mode == Some("restricted") {
                "restricted".into()
            } else {
                "standard".into()
            },
            expires_at_ms: expires_at_ms.filter(|exp| *exp > 0),
            cost_usd: 0.0,
            daily_spent_usd: 0.0,
            weekly_spent_usd: 0.0,
            spend_day: 0,
            spend_week: 0,
            unpriced_requests: 0,
            created_at_ms: now_ms(),
            last_used_at_ms: None,
            total_requests: 0,
        };
        let entry = self
            .mutate(|keys| {
                // Collision-checked id/key: regenerate until unique
                // rather than aliasing an existing key's identity.
                while keys.iter().any(|k| k.id == entry.id || k.key == entry.key) {
                    entry.id = format!("key_{}", random_hex(16));
                    entry.key = format!("sk-or-{}", random_hex(32));
                }
                keys.push(entry.clone());
                Some(entry)
            })?
            .expect("create always applies");
        Ok(entry)
    }

    /// Revoke every admin-role key. Called on dashboard password
    /// rotation: rotating the password is the operator's response to
    /// a suspected compromise, and an admin key minted before it must
    /// not survive with management access. Returns how many died.
    pub fn revoke_admin_keys(&self) -> Result<usize, String> {
        Ok(self
            .mutate(|keys| {
                let before = keys.len();
                keys.retain(|x| x.role != "admin");
                let removed = before - keys.len();
                (removed > 0).then_some(removed)
            })?
            .unwrap_or(0))
    }

    pub fn revoke(&self, id: &str) -> Result<bool, String> {
        Ok(self
            .mutate(|keys| {
                let before = keys.len();
                keys.retain(|x| x.id != id);
                (keys.len() != before).then_some(())
            })?
            .is_some())
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<bool, String> {
        Ok(self
            .mutate(|keys| {
                let entry = keys.iter_mut().find(|x| x.id == id)?;
                entry.enabled = enabled;
                Some(())
            })?
            .is_some())
    }

    /// Derived status (parity: 启用 / 已禁用 / 已封禁 / 已过期).
    pub fn status_of(k: &ApiKeyEntry, now: u128) -> &'static str {
        if k.is_expired_at(now) {
            return "expired";
        }
        if !k.enabled {
            return if k.key_type == "restricted" { "revoked" } else { "disabled" };
        }
        "enabled"
    }

    /// Return one key's full secret. Unlike `list()` (which the dashboard masks),
    /// this is the explicit "reveal" read, so the caller can show it once the
    /// operator unlocks the row.
    pub fn reveal(&self, id: &str) -> Option<ApiKeyEntry> {
        self.keys
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|x| x.id == id)
            .cloned()
    }

    /// Rotate the secret of one key (parity: the row's rotate action).
    /// A concurrent rotate of the same key loses with
    /// [`RotateError::Conflict`] instead of minting a secret the
    /// winner immediately invalidates.
    pub fn rotate(&self, id: &str) -> Result<Option<ApiKeyEntry>, RotateError> {
        self.rotate_at(id, std::time::Instant::now())
    }

    fn rotate_at(
        &self,
        id: &str,
        now: std::time::Instant,
    ) -> Result<Option<ApiKeyEntry>, RotateError> {
        const CONFLICT_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);
        {
            let mut in_flight = self
                .rotate_in_flight
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            in_flight.retain(|_, done| {
                done.is_none_or(|at| now.duration_since(at) < CONFLICT_WINDOW)
            });
            if in_flight.contains_key(id) {
                return Err(RotateError::Conflict);
            }
            in_flight.insert(id.to_string(), None);
        }
        let result = self.mutate(|keys| {
            let entry = keys.iter_mut().find(|x| x.id == id)?;
            entry.key = format!("sk-or-{}", random_hex(32));
            entry.last_used_at_ms = None;
            Some(entry.clone())
        });
        let mut in_flight = self
            .rotate_in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match &result {
            Ok(Some(_)) => {
                in_flight.insert(id.to_string(), Some(std::time::Instant::now()));
            }
            _ => {
                in_flight.remove(id);
            }
        }
        result.map_err(RotateError::Persist)
    }

    /// Patch name / type / expiry (PATCH parity beyond `enabled`).
    pub fn update_fields(
        &self,
        id: &str,
        patch: &serde_json::Value,
    ) -> Result<Option<ApiKeyEntry>, String> {
        self.mutate(|keys| {
            let entry = keys.iter_mut().find(|x| x.id == id)?;
            apply_api_key_patch(entry, patch);
            Some(entry.clone())
        })
    }

    /// Check-and-apply under the store write lock: the gate sees
    /// the exact entry the patch lands on, so a concurrent
    /// operator tightening cannot be undone by a stale admin
    /// no-op that passed its check against the old state.
    #[allow(clippy::type_complexity)]
    pub fn update_fields_checked(
        &self,
        id: &str,
        patch: &serde_json::Value,
        check: impl FnOnce(&ApiKeyEntry) -> Result<(), (u16, String)>,
    ) -> Result<Option<Result<ApiKeyEntry, (u16, String)>>, String> {
        self.mutate(|keys| {
            let entry = keys.iter_mut().find(|x| x.id == id)?;
            if let Err(refusal) = check(entry) {
                return Some(Err(refusal));
            }
            apply_api_key_patch(entry, patch);
            Some(Ok(entry.clone()))
        })
    }
}

fn apply_api_key_patch(entry: &mut ApiKeyEntry, patch: &serde_json::Value) {
        if let Some(enabled) = patch.get("enabled").and_then(|v| v.as_bool()) {
            entry.enabled = enabled;
        }
        if let Some(n) = patch.get("name").and_then(|v| v.as_str()) {
            if !n.trim().is_empty() {
                entry.name = n.to_string();
            }
        }
        if let Some(t) = patch.get("type").and_then(|v| v.as_str()) {
            entry.key_type = t.to_string();
            // Keep `type` and `role` in step in both directions, so a scoping
            // PATCH that flips the type cannot leave an admin role behind (an
            // admin bypasses the allow list entirely — see model_access_entry).
            if t == "admin" {
                entry.role = "admin".into();
            } else if entry.role == "admin" {
                entry.role = "default".into();
            }
        }
        if let Some(e) = patch.get("expiresAtMs").or_else(|| patch.get("expires_at_ms")) {
            // null (or 0) clears the expiry; the HTTP layer rejects any
            // other non-integer shape before this runs, so a malformed
            // value can never silently un-expire a key.
            entry.expires_at_ms = e.as_u64().map(|v| v as u128).filter(|exp| *exp > 0);
        }
        // Model access scoping: `all` (default) or `restricted` with an allow
        // list. Absent keys leave the current values untouched, so an
        // enable-only PATCH stays compatible.
        if let Some(mode) = patch.get("model_access_mode").and_then(|v| v.as_str()) {
            let mode = mode.trim();
            if mode == "all" || mode == "restricted" {
                entry.model_access_mode = mode.to_string();
                if mode == "all" {
                    entry.allowed_models.clear();
                    entry.allowed_combos.clear();
                }
            }
        }
        if let Some(models) = patch.get("allowed_models").and_then(|v| v.as_array()) {
            entry.allowed_models = models
                .iter()
                .filter_map(|v| v.as_str())
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
                .collect();
            entry.allowed_models.sort();
            entry.allowed_models.dedup();
        }
        if let Some(combos) = patch.get("allowed_combos").and_then(|v| v.as_array()) {
            entry.allowed_combos = combos
                .iter()
                .filter_map(|v| v.as_str())
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .collect();
            entry.allowed_combos.sort();
            entry.allowed_combos.dedup();
        }
        // Provider access is independent of model_access_mode: switching
        // the mode to "all" above clears the model/combo lists but must
        // not silently drop a provider restriction. Only an explicit
        // empty list here re-opens every provider.
        if let Some(providers) = patch.get("allowed_providers").and_then(|v| v.as_array()) {
            entry.allowed_providers = normalize_allowed_providers(
                providers
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(str::to_string)
                    .collect(),
            );
        }
        // Privacy / spend fields (camelCase parity with create). A null
        // limit clears it. An explicit usageLimitEnabled toggle is
        // stored as sent (off + stored limit = limit kept, not enforced);
        // only a limits-only patch derives it, so the dashboard (which
        // sends limits, no toggle) keeps working.
        if let Some(v) = patch
            .get("noLog")
            .or_else(|| patch.get("no_log"))
            .and_then(|v| v.as_bool())
        {
            entry.no_log = v;
        }
        for (field, snake, slot) in [
            ("dailyUsageLimitUsd", "daily_usage_limit_usd", &mut entry.daily_usage_limit_usd),
            ("weeklyUsageLimitUsd", "weekly_usage_limit_usd", &mut entry.weekly_usage_limit_usd),
        ] {
            if let Some(v) = patch.get(field).or_else(|| patch.get(snake)) {
                *slot = v.as_f64().filter(|n| n.is_finite() && *n >= 0.0);
            }
        }
        if let Some(v) = patch
            .get("usageLimitEnabled")
            .or_else(|| patch.get("usage_limit_enabled"))
            .and_then(|v| v.as_bool())
        {
            entry.usage_limit_enabled = v;
        } else if patch.get("dailyUsageLimitUsd").is_some()
            || patch.get("daily_usage_limit_usd").is_some()
            || patch.get("weeklyUsageLimitUsd").is_some()
            || patch.get("weekly_usage_limit_usd").is_some()
        {
            entry.usage_limit_enabled = usage_limit_enabled_marker(
                entry.daily_usage_limit_usd,
                entry.weekly_usage_limit_usd,
            );
        }
}

impl ApiKeyStore {
    pub fn by_id(&self, id: &str) -> Option<ApiKeyEntry> {
        self.keys
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|x| x.id == id)
            .cloned()
    }

    /// Reserve `estimate_usd` against the key's spend caps atomically.
    /// `Err(window)` when spent + reserved + estimate would cross a cap,
    /// or when the estimate is unknown (`None`) under a cap in force —
    /// an unpriced model must not spend freely under a cap. Uncapped keys
    /// reserve nothing and always pass.
    pub fn try_reserve_spend(
        &self,
        id: &str,
        estimate_usd: Option<f64>,
    ) -> Result<Option<SpendReservation>, &'static str> {
        let now = now_ms();
        let entry = {
            let keys = self.keys.read().unwrap_or_else(|e| e.into_inner());
            keys.iter().find(|x| x.id == id).cloned()
        };
        let Some(entry) = entry else {
            return Ok(None);
        };
        // The toggle is the operator's switch: a stored limit with
        // usage limits disabled must not refuse (incl. unpriced).
        let capped = entry.unpriced_blocked();
        if !capped {
            return Ok(None);
        }
        let Some(estimate) = estimate_usd.filter(|e| e.is_finite() && *e >= 0.0) else {
            return Err("unpriced");
        };
        let (daily, weekly) = entry.spend_view(now);
        let mut reservations = self
            .spend_reservations
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let held = reservations.get(id).copied().unwrap_or(0.0);
        if let Some(limit) = entry.daily_usage_limit_usd {
            if daily + held + estimate > limit {
                return Err("daily");
            }
        }
        if let Some(limit) = entry.weekly_usage_limit_usd {
            if weekly + held + estimate > limit {
                return Err("weekly");
            }
        }
        *reservations.entry(id.to_string()).or_insert(0.0) += estimate;
        Ok(Some(SpendReservation {
            reservations: self.spend_reservations.clone(),
            key_id: id.to_string(),
            amount_usd: estimate,
        }))
    }

    /// Attribute one response's cost to a key.
    ///
    /// The write lock is held across mutate+persist, so concurrent
    /// responses cannot clone-snapshot-swap each other's spend away.
    /// A capped key's ledger persists immediately — a restart must not
    /// reset spend below its limit. An uncapped key's cost counters
    /// are bookkeeping like `touch`: they persist throttled (and on
    /// `flush`), not with an fsync of the whole secret file per
    /// priced response. Best-effort: a persist failure is logged,
    /// not surfaced to the request that already completed.
    pub fn record_spend(&self, id: &str, cost_usd: Option<f64>) {
        // Writer gate across snapshot+persist: spend settling
        // during a restore + reload must charge the restored key
        // set; ungated, its snapshot could land between the
        // restore's file write and the reload and resurrect the
        // pre-restore keys (generation ordering only drops it
        // after the reload bumps the generation).
        let _writer_gate = crate::server::backup::restore_writer_gate();
        let now = now_ms();
        let snapshot = {
            let mut keys = self.keys.write().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = keys.iter_mut().find(|x| x.id == id) else {
                return;
            };
            let before = (
                entry.cost_usd,
                entry.daily_spent_usd,
                entry.weekly_spent_usd,
                entry.unpriced_requests,
                entry.spend_day,
                entry.spend_week,
            );
            entry.record_spend(cost_usd, now);
            let after = (
                entry.cost_usd,
                entry.daily_spent_usd,
                entry.weekly_spent_usd,
                entry.unpriced_requests,
                entry.spend_day,
                entry.spend_week,
            );
            if before == after {
                return; // nothing to record (e.g. a priced-at-zero response)
            }
            // Persistence immediacy only (not enforcement): any
            // stored cap, even toggled off, persists spend at once.
            let capped =
                entry.daily_usage_limit_usd.is_some() || entry.weekly_usage_limit_usd.is_some();
            let generation = self
                .generation
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            if !capped {
                let last_attempt = self
                    .last_spend_persist_attempt_ms
                    .load(std::sync::atomic::Ordering::SeqCst);
                if (now as u64).saturating_sub(last_attempt)
                    < TOUCH_PERSIST_INTERVAL_MS
                {
                    return;
                }
                self.last_spend_persist_attempt_ms
                    .store(now as u64, std::sync::atomic::Ordering::SeqCst);
            }
            (keys.clone(), generation)
        };
        if let Err(e) = self.persist_snapshot(&snapshot.0, snapshot.1) {
            tracing::warn!(error = %e, "failed to persist api key spend ledger");
        }
    }

    /// Record one authenticated use: `last_used_at_ms` only.
    /// `total_requests` is NOT counted here — auth runs before
    /// validation, spend-limit and scope verdicts, so counting at
    /// touch charged every pre-dispatch rejection (empty
    /// messages, spend cap reached, model not allowed) as a
    /// request the key supposedly made, and management calls with
    /// an admin key inflated the inference count too. The count
    /// lives in [`Self::record_request`], called once per logged
    /// request from `log_request`. In-memory state updates on
    /// every call; the file rewrite is throttled (see
    /// [`TOUCH_PERSIST_INTERVAL_MS`]) and generation-ordered, so
    /// the hot path neither fsyncs per request nor can roll disk
    /// state back.
    pub fn touch(&self, key: &str) {
        self.touch_inner(Some(key), None, false);
    }

    /// Count one completed/logged inference request against a key
    /// (by id, as `log_request` carries it). Pre-dispatch
    /// rejections never reach the log funnel and never count.
    pub fn record_request(&self, id: &str) {
        self.touch_inner(None, Some(id), true);
    }

    fn touch_inner(&self, key: Option<&str>, id: Option<&str>, count: bool) {
        // Same writer gate as record_spend: touch/record_request
        // snapshots must not land over a restore in flight.
        let _writer_gate = crate::server::backup::restore_writer_gate();
        let now = now_ms() as u64;
        let snapshot = {
            let mut keys = self.keys.write().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = keys.iter_mut().find(|x| {
                key.is_some_and(|k| crate::constant_time_eq(&x.key, k))
                    || id.is_some_and(|i| x.id == i)
            }) else {
                return;
            };
            entry.last_used_at_ms = Some(now as u128);
            if count {
                entry.total_requests += 1;
            }
            let generation = self
                .generation
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            let last_attempt = self
                .last_touch_persist_attempt_ms
                .load(std::sync::atomic::Ordering::SeqCst);
            if now.saturating_sub(last_attempt) < TOUCH_PERSIST_INTERVAL_MS {
                return;
            }
            self.last_touch_persist_attempt_ms
                .store(now, std::sync::atomic::Ordering::SeqCst);
            (keys.clone(), generation)
        };
        if let Err(e) = self.persist_snapshot(&snapshot.0, snapshot.1) {
            tracing::warn!(error = %e, "failed to persist api key usage counters; will retry");
        }
    }

    pub fn matches_enabled(&self, key: &str) -> bool {
        self.by_key(key).is_some()
    }

    /// Does this key admit a request for `model` (a bare id or
    /// `provider/model`)? `all` mode admits everything; `restricted` matches the
    /// allow lists: a bare allow-list entry matches any provider carrying that
    /// exact no-slash model id, a `provider/model` entry must match the
    /// provider+remainder identity exactly (no suffix matching), and combo names are
    /// checked separately against `allowed_combos`.
    pub fn admits_model(&self, entry: &ApiKeyEntry, model: &str, is_combo: bool) -> bool {
        self.admits_model_checked(entry, model, is_combo, true)
    }

    /// `check_provider_prefix=false` for a bare id that merely contains
    /// a slash (`meta-llama/llama-3` served by some other provider):
    /// its first segment is a model namespace, not the serving
    /// provider, so only routing's candidate filter may judge it.
    pub fn admits_model_checked(
        &self,
        entry: &ApiKeyEntry,
        model: &str,
        is_combo: bool,
        check_provider_prefix: bool,
    ) -> bool {
        // Provider access first: an explicit `provider/model` naming a
        // provider outside the key's list is refused whatever the model
        // scope says (including mode "all" and admin role). Combos and
        // bare ids carry no provider here — routing filters their
        // candidates by provider instead.
        if !is_combo && check_provider_prefix {
            if let Some((provider, _)) = model.split_once('/') {
                if !provider.is_empty() && !entry.provider_access_allows(provider) {
                    return false;
                }
            }
        }
        // Fail closed: an unknown or empty mode must not read as "all".
        // (`all` and `restricted` are the only values create/update produce,
        // but hand-edited or older files can carry anything.) Admins bypass
        // every list; a restricted default key falls through to the lists.
        // Admin bypasses the lists whatever the mode spelling (the
        // provider-prefix gate above still binds); every other
        // admission verdict already judged admin before the mode,
        // and an unknown mode on an admin key denied here alone.
        if entry.role == "admin" {
            return true;
        }
        match entry.model_access_mode.as_str() {
            "all" => return true,
            "restricted" => {}
            _ => return false,
        }
        if is_combo {
            // Exact combo name (case-insensitive to match the model branch).
            // No suffix matching: `free` must not silently grant `auto/free`
            // and every other combo ending in "free".
            let requested = model.to_ascii_lowercase();
            return entry
                .allowed_combos
                .iter()
                .any(|allowed| allowed.to_ascii_lowercase() == requested);
        }
        // Identity choke: parse the requested id at the FIRST slash
        // as provider + remainder. A qualified allow entry
        // (`provider/model`, remainder may itself contain slashes)
        // matches that identity exactly and nothing else — the old
        // suffix match let `alpha/fast-1` admit the aggregator id
        // `beta/alpha/fast-1` served by beta. A bare allow entry
        // (no slash) matches only a candidate whose model remainder
        // has no slash: `fast-1` admits `alpha/fast-1` on any
        // provider, never `beta/alpha/fast-1` (model
        // `alpha/fast-1`) and never a namespaced model id that
        // merely ends in `/fast-1`.
        let requested = canonical_lane(&model.trim().to_ascii_lowercase());
        let (req_provider, req_model) = match requested.split_once('/') {
            Some((provider, rest)) => (Some(provider), rest),
            None => (None, requested.as_str()),
        };
        entry.allowed_models.iter().any(|allowed| {
            let allowed = canonical_lane(&allowed.trim().to_ascii_lowercase());
            if allowed == "*" {
                return true;
            }
            if let Some(provider) = allowed.strip_suffix("/*") {
                return !provider.is_empty()
                    && req_provider == Some(provider)
                    && !req_model.is_empty();
            }
            if allowed.contains('/') {
                return allowed == requested;
            }
            // `search` is the reserved search pseudo-model: a bare
            // `search` entry must not remainder-match every
            // provider's `{provider}/search` on any sibling surface
            // (chat, messages, models, passthrough) — that grant is
            // `admits_search_candidate`, qualified entries only.
            if req_model == "search"
                && req_provider.is_some_and(|provider| provider != "search")
            {
                return false;
            }
            !allowed.is_empty() && !req_model.contains('/') && req_model == allowed
        })
    }

    /// Does this key admit *any* model of `provider`? Used by the provider-only
    /// passthrough paths (`x-omniroute-provider` header, audio/files): the
    /// header grants the whole provider, so an allow entry qualifies when its
    /// provider half matches — either a `provider/…` entry naming it exactly or
    /// a bare entry (which matches every provider carrying that id, and here
    /// that provider carries nothing yet, so it must not veto).
    pub fn admits_provider(&self, entry: &ApiKeyEntry, provider: &str) -> bool {
        // Provider list is a hard gate even for admin / mode "all";
        // inside it, the model scope still decides provider-wide access
        // (a restricted key naming one model does not gain the provider).
        if !entry.provider_access_allows(provider) {
            return false;
        }
        if entry.role == "admin" || entry.model_access_mode == "all" {
            return true;
        }
        if entry.model_access_mode != "restricted" {
            return false;
        }
        // Provider-wide access requires an explicit wildcard entry.
        // Naming one model of a provider (`openai/gpt-x`) must not grant
        // every other model/surface of that provider (images, audio,
        // files, batches) — those check the exact model when known and
        // fall back to this wildcard verdict only when none is named.
        entry.allowed_models.iter().any(|allowed| {
            let allowed = allowed.trim().to_ascii_lowercase();
            // `provider/` (empty model) is not a wildcard grant:
            // admits_model matches it only against an empty model,
            // so provider-wide access must not read it as `/*`.
            allowed == format!("{provider}/*") || allowed == "*"
        })
    }

    pub fn admits_candidate(&self, entry: &ApiKeyEntry, provider: &str, model: &str) -> bool {
        if !entry.provider_access_allows(provider) {
            return false;
        }
        if entry.role == "admin" || entry.model_access_mode == "all" {
            return true;
        }
        if entry.model_access_mode != "restricted" {
            return false;
        }
        let model = crate::model::strip_context_window_suffix(model).0;
        // One identity verdict only: provider + remainder judged as
        // a unit. A second bare-model call re-parsed a slash model
        // id's namespace as a provider (`deepseek/deepseek-v4` on
        // openrouter admitted by a bare `deepseek-v4` entry).
        self.admits_model(entry, &format!("{provider}/{model}"), false)
    }

    /// Whole-roster search route grant (`search/auto`): exact route
    /// entries only. A bare `auto` entry names a model some provider
    /// may carry; judged through `admits_model("search/auto")` its
    /// remainder match waived deny-whole for the entire search
    /// roster. `search/auto`, `search/*` and `*` are the only
    /// restricted grants, and the provider list still intersects
    /// (the route itself plus every roster candidate downstream).
    pub fn admits_search_route(&self, entry: &ApiKeyEntry) -> bool {
        if !entry.provider_access_allows("search") {
            return false;
        }
        if entry.role == "admin" || entry.model_access_mode == "all" {
            return true;
        }
        if entry.model_access_mode != "restricted" {
            return false;
        }
        entry.allowed_models.iter().any(|allowed| {
            matches!(
                allowed.trim().to_ascii_lowercase().as_str(),
                "search/auto" | "search/*" | "*"
            )
        })
    }

    /// One search roster candidate (`{provider}/search`): exact
    /// qualified entries only. A bare `search` entry judged through
    /// `admits_model` matched every provider's pseudo-model and so
    /// admitted the whole roster member by member; the qualified
    /// `{provider}/search`, `{provider}/*` and `*` grants remain,
    /// still intersected with the provider list.
    pub fn admits_search_candidate(&self, entry: &ApiKeyEntry, provider: &str) -> bool {
        if !entry.provider_access_allows(provider) {
            return false;
        }
        if entry.role == "admin" || entry.model_access_mode == "all" {
            return true;
        }
        if entry.model_access_mode != "restricted" {
            return false;
        }
        let provider = provider.trim().to_ascii_lowercase();
        entry.allowed_models.iter().any(|allowed| {
            let allowed = allowed.trim().to_ascii_lowercase();
            // `provider/` (empty model) grants nothing here either:
            // `admits_provider` and `admits_model` already refuse
            // it, and the search verdict must not read it as a
            // wildcard the other surfaces deny.
            allowed == "*"
                || allowed == format!("{provider}/search")
                || allowed == format!("{provider}/*")
        })
    }

    /// Resolve a presented credential to its entry. Active only:
    /// expired, disabled and placeholder entries resolve nowhere,
    /// so no caller can admit/scope/attribute from a dead key by
    /// forgetting an `is_active_at` re-check. Raw rows stay
    /// reachable via `by_id`/`list` for management/diagnostics.
    pub fn by_key(&self, key: &str) -> Option<ApiKeyEntry> {
        let now = now_ms();
        self.keys
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|x| x.is_active_at(now) && crate::constant_time_eq(&x.key, key))
            .cloned()
    }
}

fn usage_limit_enabled_marker(daily: Option<f64>, weekly: Option<f64>) -> bool {
    daily.is_some() || weekly.is_some()
}

#[cfg(test)]
mod auth_tests {
    use super::*;
    use tempfile::tempdir;


    #[test]
    fn placeholder_key_is_never_active_and_marker_survives_deletion() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("api-keys.json"),
            r#"[{"id":"k1","name":"a","key":"sk****","role":"admin","enabled":true}]"#,
        )
        .unwrap();
        let store = ApiKeyStore::new(dir.path());
        assert!(store.ever_configured());
        assert!(store.list().iter().all(|k| !k.is_active_at(now_ms())));
        std::fs::remove_file(dir.path().join("api-keys.json")).unwrap();
        let reopened = ApiKeyStore::new(dir.path());
        assert!(reopened.ever_configured(), "marker must keep inference closed");
        std::fs::remove_file(dir.path().join("api-keys.ever-configured")).unwrap();
        assert!(!ApiKeyStore::new(dir.path()).ever_configured());
    }

    #[test]
    fn placeholder_auth_locks_login_and_global_lockout_exempts_loopback() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("dashboard-auth.json"),
            format!(
                r#"{{"salt":"ab****","password_sha256":"{}","created_at_ms":1,"redacted_placeholder":true}}"#,
                "0".repeat(64)
            ),
        )
        .unwrap();
        let auth = AuthStore::new(dir.path(), None);
        assert!(auth.is_redacted_placeholder_password());
        assert!(auth.load_error().is_some());
        assert!(auth.login("anything").is_none());
        let now = now_ms();
        for _ in 0..LOGIN_GLOBAL_MAX_FAILS {
            auth.record_failed_login("203.0.113.9".parse().unwrap(), now);
        }
        assert!(auth
            .login_retry_after("198.51.100.2".parse().unwrap(), now)
            .is_some());
        assert!(auth
            .login_retry_after_exempt("127.0.0.1".parse().unwrap(), now, true)
            .is_none());
    }

    #[test]
    fn block5_reload_after_restore_auth_state_matrix() {
        // Absent document (complete restore deleted it): old
        // password + sessions die immediately, CHANGEME fallback
        // is live and persisted, exactly as a fresh boot.
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), None);
        auth.change_password("old-password", None, auth.record_generation()).unwrap();
        let session = auth.login("old-password").expect("login");
        assert!(auth.session_valid(&session));
        std::fs::remove_file(dir.path().join("dashboard-auth.json")).unwrap();
        auth.reload_after_restore();
        assert!(!auth.session_valid(&session), "session evicted");
        assert!(!auth.verify("old-password"), "old password dead");
        assert!(auth.is_default_password());
        assert!(auth.verify(CHANGEME));
        assert!(auth.load_error().is_none());
        assert!(
            dir.path().join("dashboard-auth.json").exists(),
            "fallback record persisted like boot"
        );

        // Present + changed record: adopted, old sessions evicted.
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), None);
        auth.change_password("first-password", None, auth.record_generation()).unwrap();
        let session = auth.login("first-password").expect("login");
        let other = tempdir().unwrap();
        let _ = AuthStore::new(other.path(), Some("second-password".into()));
        std::fs::copy(
            other.path().join("dashboard-auth.json"),
            dir.path().join("dashboard-auth.json"),
        )
        .unwrap();
        auth.reload_after_restore();
        assert!(!auth.session_valid(&session), "session evicted on adoption");
        assert!(!auth.verify("first-password"));
        assert!(auth.verify("second-password"));

        // Present + unchanged record: no eviction (sqlite import /
        // filtered restore reload must not log the operator out).
        let session = auth.login("second-password").expect("login");
        auth.reload_after_restore();
        assert!(auth.session_valid(&session), "unchanged record keeps session");

        // Absent beside a quarantined corrupt record: locked,
        // never CHANGEME, sessions evicted.
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), None);
        auth.change_password("old-password", None, auth.record_generation()).unwrap();
        let session = auth.login("old-password").expect("login");
        std::fs::remove_file(dir.path().join("dashboard-auth.json")).unwrap();
        std::fs::write(
            dir.path().join("dashboard-auth.json.corrupt-1-2-0"),
            "{corrupt",
        )
        .unwrap();
        auth.reload_after_restore();
        assert!(!auth.session_valid(&session));
        assert!(!auth.verify("old-password"));
        assert!(!auth.verify(CHANGEME), "no CHANGEME resurrection");
        assert!(auth.load_error().is_some());

        // Present + corrupt: locked, corrupt bytes quarantined,
        // stale cached password dead.
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), None);
        auth.change_password("old-password", None, auth.record_generation()).unwrap();
        let session = auth.login("old-password").expect("login");
        std::fs::write(dir.path().join("dashboard-auth.json"), "{corrupt").unwrap();
        auth.reload_after_restore();
        assert!(!auth.session_valid(&session));
        assert!(!auth.verify("old-password"));
        assert!(!auth.verify(CHANGEME));
        assert!(auth.load_error().is_some());
        let quarantined = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("dashboard-auth.json.corrupt-")
            });
        assert!(quarantined, "corrupt bytes quarantined, not overwritten");
    }

    #[test]
    fn block6_env_pin_wins_reload_matrix() {
        // B1: reload must mirror boot. With OMNIROUTE_ADMIN_PASSWORD
        // pinned, no restored/absent/corrupt auth state may downgrade
        // login to CHANGEME, a restored password, or a lockout.
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("pinned-password".into()));
        let session = auth.login("pinned-password").expect("login");
        // Absent document.
        std::fs::remove_file(dir.path().join("dashboard-auth.json")).unwrap();
        auth.reload_after_restore();
        assert!(!auth.session_valid(&session), "session evicted");
        assert!(auth.verify("pinned-password"), "pin re-applied, not CHANGEME");
        assert!(!auth.verify(CHANGEME));
        assert!(!auth.is_default_password());
        assert!(auth.load_error().is_none(), "{:?}", auth.load_error());
        assert!(
            AuthStore::new(dir.path(), None).verify("pinned-password"),
            "re-pinned record persisted"
        );
        // Absent beside a quarantine marker: pin wins over the lock.
        std::fs::remove_file(dir.path().join("dashboard-auth.json")).unwrap();
        std::fs::write(
            dir.path().join("dashboard-auth.json.corrupt-1-2-0"),
            "{corrupt",
        )
        .unwrap();
        auth.reload_after_restore();
        assert!(auth.verify("pinned-password"), "pin beats quarantine lock");
        assert!(!auth.verify(CHANGEME));
        assert!(auth.load_error().is_none(), "{:?}", auth.load_error());
        // Present + different restored record: pin overrides it now,
        // not only at the next restart.
        let other = tempdir().unwrap();
        let _ = AuthStore::new(other.path(), Some("restored-password".into()));
        std::fs::copy(
            other.path().join("dashboard-auth.json"),
            dir.path().join("dashboard-auth.json"),
        )
        .unwrap();
        auth.reload_after_restore();
        assert!(auth.verify("pinned-password"), "pin overrides restored record");
        assert!(!auth.verify("restored-password"));
        assert!(auth.load_error().is_none());
        // Present + corrupt: quarantined, pin live, not locked.
        std::fs::write(dir.path().join("dashboard-auth.json"), "{corrupt").unwrap();
        auth.reload_after_restore();
        assert!(auth.verify("pinned-password"), "pin beats corrupt record");
        assert!(auth.load_error().is_none(), "{:?}", auth.load_error());
        // Present + redacted placeholder: pin replaces it.
        std::fs::write(
            dir.path().join("dashboard-auth.json"),
            format!(
                r#"{{"salt":"ab****","password_sha256":"{}","created_at_ms":1,"redacted_placeholder":true}}"#,
                "0".repeat(64)
            ),
        )
        .unwrap();
        auth.reload_after_restore();
        assert!(auth.verify("pinned-password"), "pin beats placeholder");
        assert!(!auth.is_redacted_placeholder_password());
        assert!(auth.load_error().is_none(), "{:?}", auth.load_error());
    }

    #[test]
    fn block6_auth_writers_wait_for_restore_gate() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // B2: change_password blocks on the restore writer gate (a
        // rotation mid-restore must not be overwritten/resurrected by
        // the restore), and the KDF upgrade skips while it is held.
        let dir = tempdir().unwrap();
        let auth = std::sync::Arc::new(AuthStore::new(dir.path(), None));
        auth.change_password("first-password", None, auth.record_generation())
            .unwrap();
        let gate = crate::server::backup::restore_writer_gate();
        let (tx, rx) = std::sync::mpsc::channel();
        let writer = {
            let auth = auth.clone();
            std::thread::spawn(move || {
                let result =
                    auth.change_password("second-password", None, auth.record_generation());
                let _ = tx.send(result.is_ok());
            })
        };
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(700)).is_err(),
            "change_password must wait out a restore in flight"
        );
        drop(gate);
        assert!(rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap());
        writer.join().unwrap();
        assert!(auth.verify("second-password"));

        // KDF upgrade: legacy record verifies under the gate but the
        // upgrade write is skipped, leaving the legacy bytes for the
        // restore to replace; after the gate it upgrades.
        let dir2 = tempdir().unwrap();
        let salt = "0123456789abcdef".to_string();
        let legacy = DashboardAuth {
            password_sha256: hash_with_salt("legacy-password", &salt),
            salt,
            created_at_ms: 1,
            kdf: None,
            kdf_iterations: None,
            default_password: false,
            redacted_placeholder: false,
        };
        std::fs::write(
            dir2.path().join("dashboard-auth.json"),
            serde_json::to_string(&legacy).unwrap(),
        )
        .unwrap();
        let auth2 = std::sync::Arc::new(AuthStore::new(dir2.path(), None));
        let gate = crate::server::backup::restore_writer_gate();
        let verifier = {
            let auth2 = auth2.clone();
            std::thread::spawn(move || auth2.verify("legacy-password"))
        };
        assert!(verifier.join().unwrap(), "verify still succeeds");
        let on_disk: DashboardAuth = serde_json::from_str(
            &std::fs::read_to_string(dir2.path().join("dashboard-auth.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(on_disk.kdf, None, "KDF upgrade skipped under restore gate");
        drop(gate);
        // A transient gate holder from a parallel test can still
        // make one verify skip the upgrade; poll until it lands.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let upgraded = loop {
            assert!(auth2.verify("legacy-password"));
            let on_disk: DashboardAuth = serde_json::from_str(
                &std::fs::read_to_string(dir2.path().join("dashboard-auth.json")).unwrap(),
            )
            .unwrap();
            if on_disk.kdf.as_deref() == Some(PASSWORD_KDF) || std::time::Instant::now() >= deadline
            {
                break on_disk;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        };
        assert_eq!(upgraded.kdf.as_deref(), Some(PASSWORD_KDF));
    }

    #[test]
    fn block7_adoption_waits_for_restore_gate_env_pin() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // Eli BLOCK7 major: a login/session check landing
        // between a restore's auth-document write and its reload
        // adopted the restored record first — the reload then
        // captured the moved generation (vault stayed unlocked)
        // and, under an env pin, the restored password verified
        // until the reload re-pinned. Adoption now crosses the
        // writer gate and answers from the post-gate cache.
        let dir = tempdir().unwrap();
        let auth = std::sync::Arc::new(AuthStore::new(
            dir.path(),
            Some("pinned-password".into()),
        ));
        let session = auth.login("pinned-password").expect("login");
        let gate = crate::server::backup::restore_writer_gate();
        // Restore writes the restored record under the gate.
        let other = tempdir().unwrap();
        let _ = AuthStore::new(other.path(), Some("restored-password".into()));
        std::fs::copy(
            other.path().join("dashboard-auth.json"),
            dir.path().join("dashboard-auth.json"),
        )
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let login = {
            let auth = auth.clone();
            std::thread::spawn(move || {
                let _ = tx.send(auth.verify("restored-password"));
            })
        };
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(700)).is_err(),
            "adoption must wait out the restore gated section"
        );
        // Reload (reentrant under the gate) re-pins.
        auth.reload_after_restore();
        drop(gate);
        assert!(
            !rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap(),
            "restored password must never verify under an env pin"
        );
        login.join().unwrap();
        assert!(auth.verify("pinned-password"));
        assert!(!auth.verify("restored-password"));
        assert!(!auth.session_valid(&session), "pre-restore session evicted");
    }

    #[test]
    fn block7_session_writers_wait_for_gate_and_mint_rechecks_generation() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // Writers x {restore, password change}: logout and the
        // login mint persist the sessions document, so both
        // cross the gate; a mint that waited out a password
        // change rechecks the generation inside the gate and
        // the login re-verifies (and fails) against the new
        // record instead of binding to it.
        let dir = tempdir().unwrap();
        let auth = std::sync::Arc::new(AuthStore::new(dir.path(), None));
        auth.change_password("first-password", None, auth.record_generation())
            .unwrap();
        let session = auth.login("first-password").expect("login");
        let gate = crate::server::backup::restore_writer_gate();
        let (tx, rx) = std::sync::mpsc::channel();
        let logout = {
            let auth = auth.clone();
            std::thread::spawn(move || {
                let _ = tx.send(auth.logout(&session).is_ok());
            })
        };
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(500)).is_err(),
            "logout persist must wait out a restore in flight"
        );
        drop(gate);
        assert!(rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap());
        logout.join().unwrap();

        let gate = crate::server::backup::restore_writer_gate();
        let (tx, rx) = std::sync::mpsc::channel();
        let login = {
            let auth = auth.clone();
            std::thread::spawn(move || {
                let _ = tx.send(auth.login_result("first-password"));
            })
        };
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(500)).is_err(),
            "login mint must wait out a restore in flight"
        );
        // Password change inside the gated section (reentrant).
        auth.change_password("second-password", None, auth.record_generation())
            .unwrap();
        drop(gate);
        let result = rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap();
        login.join().unwrap();
        assert!(
            matches!(result, Ok(None)),
            "stale-password login must not mint under the new record: {result:?}"
        );
        assert!(auth.login("second-password").is_some());
    }

    #[test]
    fn block7_proof_recheck_inside_gate_after_password_change() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // The vault unlock/rekey choke: a proof captured before
        // a password-change/force-lock composite is rechecked
        // inside the gate, so the stale session's writer never
        // runs after the force-lock; the keeper's fresh proof
        // still applies.
        let dir = tempdir().unwrap();
        let auth = std::sync::Arc::new(AuthStore::new(dir.path(), None));
        auth.change_password("first-password", None, auth.record_generation())
            .unwrap();
        let keeper = auth.login("first-password").expect("keeper login");
        let stale = auth.login("first-password").expect("stale login");
        let generation = auth.record_generation();
        let gate = crate::server::backup::restore_writer_gate();
        let (tx, rx) = std::sync::mpsc::channel();
        let writer = {
            let auth = auth.clone();
            std::thread::spawn(move || {
                let applied =
                    auth.apply_with_current_proof(&stale, generation, || true);
                let _ = tx.send(applied);
            })
        };
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(500)).is_err(),
            "proof writer must wait out the gated section"
        );
        auth.change_password(
            "second-password",
            Some(&keeper),
            auth.record_generation(),
        )
        .unwrap();
        drop(gate);
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap(),
            None,
            "stale proof must not apply after the rotation"
        );
        writer.join().unwrap();
        assert_eq!(
            auth.apply_with_current_proof(
                &keeper,
                auth.record_generation(),
                || true
            ),
            Some(true),
            "keeper proof at the new generation applies"
        );
    }

    #[test]
    fn block6_changeme_persist_failure_locks_and_reload_clears_write_blocked() {
        // Majors: an unpersistable CHANGEME fallback must surface as
        // a locked login (load_error), not warn-only; and a later
        // successful reload clears write_blocked so password change
        // works again without a restart. Persist failure is
        // injected with a data dir under a regular file (chmod
        // does not stop root, and this suite runs as root here).
        let dir = tempdir().unwrap();
        let mut auth = AuthStore::new(dir.path(), None);
        auth.change_password("old-password", None, auth.record_generation())
            .unwrap();
        std::fs::remove_file(dir.path().join("dashboard-auth.json")).unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "not a directory").unwrap();
        auth.record_data_dir = Some(blocker.join("sub"));
        auth.adopt_restored_record(hashed(CHANGEME), None, true);
        assert!(
            auth.load_error().is_some(),
            "unpersisted CHANGEME fallback must lock login, not warn only"
        );
        assert!(auth.write_blocked());
        // Writable again: reload persists the fallback and unblocks.
        auth.record_data_dir = Some(dir.path().to_path_buf());
        auth.reload_after_restore();
        assert!(auth.load_error().is_none(), "{:?}", auth.load_error());
        assert!(!auth.write_blocked());
        assert!(auth.verify(CHANGEME));
        auth.change_password("new-password", None, auth.record_generation())
            .expect("write_blocked cleared by successful reload");
        assert!(auth.verify("new-password"));
    }

    #[test]
    fn block6_store_write_blocked_clears_on_valid_reload() {
        // Major family (StoreHealth): a store write-blocked at
        // boot (corrupt document, quarantine impossible) must
        // recover when a restore reload lands a valid document,
        // without a restart; a still-corrupt reload re-blocks.
        // The boot verdict is injected directly: chmod-based
        // quarantine failure does not reproduce as root.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("api-keys.json"), "{corrupt").unwrap();
        let store = ApiKeyStore::new(dir.path());
        assert!(store.load_error().is_some(), "corrupt boot surfaces load_error");
        store.health.block_after_reload(
            "api-keys.json is corrupt and could not be quarantined; writes blocked"
                .to_string(),
        );
        assert!(
            store
                .try_create(
                    "k", "default", None, vec![], vec![], false, false, false, None,
                    None, false, None,
                )
                .is_err(),
            "write-blocked store refuses mutation"
        );
        // Restore lands a valid document; reload unblocks.
        std::fs::write(dir.path().join("api-keys.json"), "[]").unwrap();
        store.reload();
        assert!(store.load_error().is_none(), "{:?}", store.load_error());
        store
            .try_create(
                "k", "default", None, vec![], vec![], false, false, false, None, None,
                false, None,
            )
            .expect("mutation works after valid reload");
        // Still-corrupt reload re-blocks with a fresh error.
        std::fs::write(dir.path().join("api-keys.json"), "{corrupt").unwrap();
        store.reload();
        assert!(store.load_error().is_some());
        assert!(
            store
                .try_create(
                    "k2", "default", None, vec![], vec![], false, false, false, None,
                    None, false, None,
                )
                .is_err(),
            "corrupt reload re-blocks writes"
        );
    }

    #[test]
    fn touch_and_record_spend_do_not_overwrite_write_blocked_document() {
        // `touch`/`record_spend` persist snapshots directly,
        // bypassing `mutate`'s health check: ungated, they
        // overwrote a corrupt document a reload had write-blocked
        // with the in-memory keys. The gate now sits in
        // `persist_snapshot`, so bookkeeping persists refuse too
        // (and a read-only store never writes through them).
        let dir = tempdir().unwrap();
        let path = dir.path().join("api-keys.json");
        let store = ApiKeyStore::new(dir.path());
        let created = store.create(
            "k", "default", None, vec![], vec![], false, false, false,
            Some(10.0), None, false, None,
        );
        std::fs::write(&path, "{corrupt").unwrap();
        store.reload();
        assert!(store.load_error().is_some(), "corrupt reload write-blocks");
        // Force both throttled persists to attempt a write; the
        // capped key's spend persist is immediate regardless.
        store
            .last_touch_persist_attempt_ms
            .store(0, std::sync::atomic::Ordering::SeqCst);
        store
            .last_spend_persist_attempt_ms
            .store(0, std::sync::atomic::Ordering::SeqCst);
        store.touch(&created.key);
        store.record_request(&created.id);
        store.record_spend(&created.id, Some(0.5));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{corrupt",
            "bookkeeping persists must not overwrite the blocked document"
        );
        // Read-only sibling: same bookkeeping on a read-only
        // store leaves a valid document byte-identical.
        let valid = serde_json::to_string_pretty(&store.list()).unwrap();
        std::fs::write(&path, &valid).unwrap();
        let read_only = ApiKeyStore::new_read_only(dir.path());
        read_only.touch(&created.key);
        read_only.record_request(&created.id);
        read_only.record_spend(&created.id, Some(0.5));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            valid,
            "read-only store bookkeeping must not write"
        );
    }

    #[test]
    fn direct_loopback_never_locks_but_proxied_and_rotating_lanes_do() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("pw".into()));
        let now = now_ms();
        let loopback = LoginIdentity::Ip("127.0.0.1".parse().unwrap());
        for _ in 0..50 {
            assert!(auth.reserve_login_attempt(loopback, now, true).is_ok());
        }
        assert!(auth.login_retry_after_exempt("127.0.0.1".parse().unwrap(), now, true).is_none());
        let released = LoginIdentity::ProxiedUnknown;
        for _ in 0..(LOGIN_MAX_FAILS + 5) {
            assert!(auth.reserve_login_attempt(released, now, false).is_ok());
            auth.release_login_attempt(released, false);
        }
        let proxied = LoginIdentity::Ip("203.0.113.9".parse().unwrap());
        for _ in 0..LOGIN_MAX_FAILS {
            assert!(auth.reserve_login_attempt(proxied, now, false).is_ok());
        }
        assert!(auth.reserve_login_attempt(proxied, now, false).is_err());
        for i in 0..LOGIN_GLOBAL_MAX_FAILS {
            let identity = LoginIdentity::Ip(format!("198.51.100.{i}").parse().unwrap());
            let _ = auth.reserve_login_attempt(identity, now, false);
        }
        let fresh = LoginIdentity::Ip("192.0.2.55".parse().unwrap());
        assert!(
            auth.reserve_login_attempt(fresh, now, false).is_err(),
            "rotating forwarded identities share the global ceiling"
        );
        assert!(auth.reserve_login_attempt(loopback, now, true).is_ok());
    }

    #[test]
    fn candidate_admission_judges_every_combo_member() {
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let mut entry = store
            .try_create("k", "user", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        entry.model_access_mode = "restricted".to_string();
        entry.allowed_models = vec!["fast-1".to_string()];
        entry.allowed_combos = vec!["mix".to_string()];
        assert!(store.admits_candidate(&entry, "alpha", "fast-1"));
        assert!(!store.admits_candidate(&entry, "beta", "slow-1"));
        entry.allowed_models = vec!["alpha/*".to_string()];
        assert!(store.admits_candidate(&entry, "alpha", "anything"));
        assert!(!store.admits_candidate(&entry, "beta", "anything"));
        entry.allowed_models = vec!["alpha/fast-1".to_string()];
        assert!(store.admits_candidate(&entry, "alpha", "fast-1"));
        assert!(!store.admits_candidate(&entry, "beta", "fast-1"));
        entry.allowed_providers = vec!["beta".to_string()];
        assert!(!store.admits_candidate(&entry, "alpha", "fast-1"));
        entry.model_access_mode = "all".to_string();
        assert!(store.admits_candidate(&entry, "beta", "slow-1"));
        assert!(!store.admits_candidate(&entry, "alpha", "fast-1"));
        entry.role = "admin".to_string();
        assert!(!store.admits_candidate(&entry, "alpha", "fast-1"));
        entry.allowed_providers = Vec::new();
        assert!(store.admits_candidate(&entry, "alpha", "fast-1"));
    }

    #[test]
    fn slash_model_ids_never_suffix_match_an_allow_entry() {
        // Eli BLOCK #344 blocker 1: identity is provider + remainder
        // split at the first slash. Qualified entries are exact;
        // bare entries match only a no-slash model remainder.
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let mut entry = store
            .try_create(
                "k", "user", None, vec![], vec![], false, false, false, None, None, false,
                None,
            )
            .unwrap();
        entry.model_access_mode = "restricted".to_string();
        // Qualified entry: aggregator id on another provider refused.
        entry.allowed_models = vec!["alpha/fast-1".to_string()];
        assert!(store.admits_candidate(&entry, "alpha", "fast-1"));
        assert!(!store.admits_candidate(&entry, "beta", "alpha/fast-1"));
        assert!(!store.admits_model(&entry, "beta/alpha/fast-1", false));
        assert!(!store.admits_model(&entry, "fast-1", false));
        // Bare entry: any provider carrying the no-slash id, never a
        // slash model id ending in it.
        entry.allowed_models = vec!["fast-1".to_string()];
        assert!(store.admits_candidate(&entry, "alpha", "fast-1"));
        assert!(store.admits_candidate(&entry, "beta", "fast-1"));
        assert!(!store.admits_candidate(&entry, "beta", "alpha/fast-1"));
        assert!(!store.admits_model(&entry, "beta/alpha/fast-1", false));
        // Namespaced model id: bare entry for its last segment does
        // not admit it on an aggregator; the full qualified entry does.
        entry.allowed_models = vec!["deepseek-v4".to_string()];
        assert!(!store.admits_candidate(&entry, "openrouter", "deepseek/deepseek-v4"));
        entry.allowed_models = vec!["openrouter/deepseek/deepseek-v4".to_string()];
        assert!(store.admits_candidate(&entry, "openrouter", "deepseek/deepseek-v4"));
        assert!(!store.admits_candidate(&entry, "beta", "openrouter/deepseek/deepseek-v4"));
        // Provider wildcard is provider-exact, slash models included.
        entry.allowed_models = vec!["alpha/*".to_string()];
        assert!(store.admits_candidate(&entry, "alpha", "beta/fast-1"));
        assert!(!store.admits_candidate(&entry, "beta", "alpha/fast-1"));
        assert!(!store.admits_model(&entry, "alpha/", false));
    }

    #[test]
    fn search_route_grant_is_exact_never_bare_auto_or_search() {
        // Eli BLOCK #344 round 2 blocker 1: bare `auto` remainder-
        // matched `search/auto` and waived deny-whole roster-wide.
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let mut entry = store
            .try_create(
                "k", "user", None, vec![], vec![], false, false, false, None, None, false,
                None,
            )
            .unwrap();
        entry.model_access_mode = "restricted".to_string();
        entry.allowed_models = vec!["auto".to_string()];
        assert!(!store.admits_search_route(&entry));
        // Bare `auto` still names a real chat model on any provider,
        // and still does not grant the auto/* combos.
        assert!(store.admits_candidate(&entry, "alpha", "auto"));
        assert!(!store.admits_model(&entry, "auto/best", true));
        assert!(!store.admits_model(&entry, "auto/free", true));
        // Bare `search` admits no roster candidate either, on any
        // sibling surface judging the generic model verdict.
        entry.allowed_models = vec!["search".to_string()];
        assert!(!store.admits_search_route(&entry));
        assert!(!store.admits_search_candidate(&entry, "tavily"));
        assert!(!store.admits_model(&entry, "tavily/search", false));
        assert!(!store.admits_candidate(&entry, "tavily", "search"));
        entry.allowed_models = vec!["tavily/search".to_string()];
        assert!(store.admits_model(&entry, "tavily/search", false));
        assert!(store.admits_candidate(&entry, "tavily", "search"));
        assert!(!store.admits_candidate(&entry, "exa", "search"));
        // Exact route grants, each still provider-intersected.
        for grant in ["search/auto", "search/*", "*"] {
            entry.allowed_models = vec![grant.to_string()];
            entry.allowed_providers = Vec::new();
            assert!(store.admits_search_route(&entry), "{grant}");
            entry.allowed_providers = vec!["exa".to_string()];
            assert!(!store.admits_search_route(&entry), "{grant} provider gate");
        }
        // Qualified candidate grants stay provider-exact.
        entry.allowed_providers = Vec::new();
        entry.allowed_models = vec!["exa/search".to_string()];
        assert!(store.admits_search_candidate(&entry, "exa"));
        assert!(!store.admits_search_candidate(&entry, "tavily"));
        entry.allowed_models = vec!["exa/*".to_string()];
        assert!(store.admits_search_candidate(&entry, "exa"));
        // `provider/` (empty model) is not a grant on any surface.
        entry.allowed_models = vec!["exa/".to_string()];
        assert!(!store.admits_search_candidate(&entry, "exa"));
        assert!(!store.admits_provider(&entry, "exa"));
        assert!(!store.admits_model(&entry, "exa/search", false));
        entry.allowed_providers = vec!["tavily".to_string()];
        assert!(!store.admits_search_candidate(&entry, "exa"));
        // Admin + unknown mode: same bypass as every other verdict,
        // provider list still binds.
        entry.role = "admin".to_string();
        entry.model_access_mode = "bogus".to_string();
        entry.allowed_providers = Vec::new();
        assert!(store.admits_model(&entry, "exa/search", false));
        assert!(store.admits_search_candidate(&entry, "exa"));
        entry.allowed_providers = vec!["tavily".to_string()];
        assert!(!store.admits_model(&entry, "exa/search", false));
        // Non-admin unknown mode stays fail-closed.
        entry.role = "user".to_string();
        entry.allowed_providers = Vec::new();
        assert!(!store.admits_model(&entry, "exa/search", false));
    }

    #[test]
    fn dashboard_session_survives_restart_but_not_logout_or_password_change() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("pw-one".into()));
        let token = auth.login("pw-one").unwrap();
        drop(auth);
        let auth = AuthStore::new(dir.path(), None);
        assert!(auth.session_valid(&token), "restart keeps session");
        auth.logout(&token).unwrap();
        drop(auth);
        let auth = AuthStore::new(dir.path(), None);
        assert!(!auth.session_valid(&token), "logout persists");
        let token = auth.login("pw-one").unwrap();
        auth.change_password("pw-two", None, auth.record_generation()).unwrap();
        drop(auth);
        let auth = AuthStore::new(dir.path(), None);
        assert!(!auth.session_valid(&token), "password change evicts");
    }

    #[test]
    fn stale_generation_mint_is_refused_after_rotation() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("pw-one".into()));
        // A login that verified against pw-one captures this
        // generation; rotation landing before its mint must refuse.
        let generation = auth
            .record_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        auth.change_password("pw-two", None, auth.record_generation()).unwrap();
        assert!(auth.mint_session(Some(generation)).unwrap().is_none());
        assert!(auth.login("pw-one").is_none());
        assert!(auth.login("pw-two").is_some());
    }

    #[test]
    fn keeper_session_survives_restart_after_password_change() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("pw-one".into()));
        let keeper = auth.login("pw-one").unwrap();
        let other = auth.login("pw-one").unwrap();
        let degraded = auth
            .change_password("pw-two", Some(&keeper), auth.record_generation())
            .unwrap();
        assert!(!degraded, "keeper persistence is not degraded");
        drop(auth);
        let auth = AuthStore::new(dir.path(), None);
        assert!(
            auth.session_valid(&keeper),
            "keeper promoted to the new generation and persisted"
        );
        assert!(!auth.session_valid(&other), "other sessions stay revoked");
    }

    #[test]
    fn stale_proof_cannot_re_rotate_after_recovery() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("pw-one".into()));
        let keeper = auth.login("pw-one").unwrap();
        // Proof captured under pw-one, then operator recovery rotates.
        let generation = auth.record_generation();
        auth.change_password("pw-two", None, auth.record_generation())
            .unwrap();
        assert!(matches!(
            auth.change_password("pw-three", Some(&keeper), generation),
            Err(ChangePasswordError::Stale)
        ));
        assert!(auth.verify("pw-two"), "recovery password unchanged");
        assert!(!auth.verify("pw-three"));
        // Keeper revoked by logout: same-generation proof is stale too.
        let keeper = auth.login("pw-two").unwrap();
        let generation = auth.record_generation();
        auth.logout(&keeper).unwrap();
        assert!(matches!(
            auth.change_password("pw-three", Some(&keeper), generation),
            Err(ChangePasswordError::Stale)
        ));
        assert!(auth.verify("pw-two"));
    }

    #[test]
    fn proof_apply_refuses_after_rotation_or_revocation() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("pw-one".into()));
        let token = auth.login("pw-one").unwrap();
        let generation = auth.record_generation();
        assert_eq!(
            auth.apply_with_current_proof(&token, generation, || 7),
            Some(7)
        );
        auth.change_password("pw-two", None, auth.record_generation())
            .unwrap();
        let mut ran = false;
        assert_eq!(
            auth.apply_with_current_proof(&token, generation, || {
                ran = true;
                7
            }),
            None
        );
        assert!(!ran, "stale proof never applies");
        let token = auth.login("pw-two").unwrap();
        let generation = auth.record_generation();
        auth.logout(&token).unwrap();
        assert_eq!(
            auth.apply_with_current_proof(&token, generation, || 7),
            None
        );
    }

    #[test]
    fn unadopted_disk_reset_blocks_stale_change_and_proof() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("pw-one".into()));
        let keeper = auth.login("pw-one").unwrap();
        let generation = auth.record_generation();
        // Operator recovery lands on disk; no request adopts it.
        reset_password(dir.path(), "recovery-pw").unwrap();
        assert!(matches!(
            auth.change_password("pw-three", Some(&keeper), generation),
            Err(ChangePasswordError::Stale)
        ));
        assert_eq!(
            auth.apply_with_current_proof(&keeper, generation, || 7),
            None
        );
        // Recovery record intact and adoptable.
        assert!(auth.verify("recovery-pw"));
        assert!(!auth.session_valid(&keeper));
    }

    #[test]
    fn finish_mint_refuses_token_when_generation_moved_mid_mint() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("pw-one".into()));
        let tag = auth.record_generation();
        let token = format!("sess_{}", random_hex(32));
        auth.sessions
            .insert(session_key(&token), (now_ms() + 60_000, tag));
        // Rotation bump lands between mint check and finish.
        auth.record_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            auth.finish_mint(token.clone(), tag, Ok(PersistOutcome::Written))
                .unwrap(),
            None
        );
        assert!(!auth.sessions.contains_key(&session_key(&token)));
        assert!(!auth.session_valid(&token));
    }

    #[test]
    fn session_valid_rejects_old_generation_before_retain() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("pw-one".into()));
        let token = auth.login("pw-one").unwrap();
        assert!(auth.session_valid(&token));
        // Bump without retain (adoption window): token is revoked.
        auth.record_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert!(!auth.session_valid(&token));
    }

    #[test]
    fn expired_or_wrong_generation_keeper_is_stale() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("pw-one".into()));
        let generation = auth.record_generation();
        auth.sessions.insert(
            session_key("sess_expired_keeper"),
            (now_ms().saturating_sub(1), generation),
        );
        assert!(matches!(
            auth.change_password("pw-two", Some("sess_expired_keeper"), generation),
            Err(ChangePasswordError::Stale)
        ));
        auth.sessions.insert(
            session_key("sess_wrong_gen_keeper"),
            (now_ms() + 60_000, generation + 9),
        );
        assert!(matches!(
            auth.change_password("pw-two", Some("sess_wrong_gen_keeper"), generation),
            Err(ChangePasswordError::Stale)
        ));
        assert_eq!(auth.record_generation(), generation);
        assert!(auth.verify("pw-one"), "stale changes leave password intact");
    }

    #[test]
    fn logout_persist_failure_falls_back_to_delete_or_propagates() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("pw-one".into()));
        let token = auth.login("pw-one").unwrap();
        let sessions_path = dir.path().join("dashboard-sessions.json");
        // Empty directory at the path: rename fails, delete
        // fallback succeeds, revocation stays durable.
        std::fs::remove_file(&sessions_path).unwrap();
        std::fs::create_dir(&sessions_path).unwrap();
        auth.logout(&token).unwrap();
        drop(auth);
        let auth = AuthStore::new(dir.path(), None);
        assert!(
            !auth.session_valid(&token),
            "fallback delete keeps logout durable"
        );
        // Non-empty directory: write and delete both fail, the
        // error propagates instead of a false success.
        let token = auth.login("pw-one").unwrap();
        std::fs::remove_file(&sessions_path).unwrap();
        std::fs::create_dir(&sessions_path).unwrap();
        std::fs::write(sessions_path.join("blocker"), "x").unwrap();
        assert!(auth.logout(&token).is_err());
        assert!(!auth.session_valid(&token), "in-memory revocation stands");
    }

    #[test]
    fn login_refuses_unpersistable_session() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("pw-one".into()));
        let sessions_path = dir.path().join("dashboard-sessions.json");
        std::fs::create_dir(&sessions_path).unwrap();
        // Correct password, but the mint cannot persist: Err, not a
        // token that silently dies on restart, and not Ok(None)
        // (which the handler would count as a failed login).
        assert!(auth.login_result("pw-one").is_err());
        // The fallback deleted the blocking directory, so the next
        // login persists normally.
        assert!(auth.login_result("pw-one").unwrap().is_some());
    }

    #[test]
    fn missing_record_beside_quarantine_stays_locked() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("dashboard-auth.json.corrupt-1-2-0"),
            "garbage",
        )
        .unwrap();
        let auth = AuthStore::new(dir.path(), None);
        assert!(auth.load_error().is_some());
        assert!(auth.login("CHANGEME").is_none(), "no CHANGEME resurrection");
    }

    #[test]
    fn free_lane_spellings_are_interchangeable_in_an_allow_list() {
        // One upstream answers to two provider names. Naming the model under
        // either spelling (or bare) must grant the same access, on the request
        // path and in the picker alike.
        for spelling in [
            "opencode/beam-free",
            "opencode-zen/beam-free",
            "beam-free",
        ] {
            let dir = tempdir().unwrap();
            let store = ApiKeyStore::new(dir.path());
            let created = store.create(
                "lane",
                "default",
                Some("restricted"),
                vec![spelling.to_string()],
                vec![],
                false,
                false,
                false,
                None,
                None,
                false,
                None,
            );
            for requested in ["opencode/beam-free", "opencode-zen/beam-free"] {
                assert!(
                    store.admits_model(&created, requested, false),
                    "allow {spelling:?} must admit {requested:?}"
                );
            }
            // A different model of the same upstream stays refused.
            assert!(!store.admits_model(&created, "opencode/big-pickle", false));
        }
    }

    #[test]
    fn restricted_key_admits_only_its_allow_lists() {
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let created = store.create(
            "scoped",
            "default",
            Some("restricted"),
            vec!["deepseek-v4.1-flash".into(), "openrouter/deepseek/deepseek-v4.1-flash".into()],
            vec!["coding-flash".into()],
            false,
            false,
            false,
            None,
            None,
            false,
            None,
        );

        // Bare allow-list entry matches any provider carrying the id…
        assert!(store.admits_model(&created, "opencode-go/deepseek-v4.1-flash", false));
        assert!(store.admits_model(&created, "deepseek-v4.1-flash", false));
        // …and an exact provider/model entry too.
        assert!(store.admits_model(&created, "openrouter/deepseek/deepseek-v4.1-flash", false));
        // A combo is gated by the combo list only.
        assert!(store.admits_model(&created, "coding-flash", true));
        assert!(!store.admits_model(&created, "coding-free", true));
        // Anything else is refused.
        assert!(!store.admits_model(&created, "opencode-zen/beam-free", false));
        assert!(!store.admits_model(&created, "kimi-k2.7-code", false));
    }

    #[test]
    fn all_mode_key_admits_everything() {
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let created = store.create(
            "open",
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
        assert!(store.admits_model(&created, "anything/any-model", false));
        assert!(store.admits_model(&created, "any-combo", true));
    }

    #[test]
    fn provider_access_empty_is_all_nonempty_is_deny_by_default() {
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        // Back-compat: a key with no provider list reaches every provider.
        let open = store.create(
            "open", "default", Some("all"), vec![], vec![],
            false, false, false, None, None, false, None,
        );
        assert!(open.provider_access_allows("openai"));
        assert!(store.admits_model(&open, "openai/gpt-x", false));
        assert!(store.admits_provider(&open, "openai"));

        // Non-empty list, mode "all": only the listed providers, even
        // though every model is otherwise allowed.
        let scoped = store
            .try_create_scoped(
                "scoped", "default", Some("all"), vec![], vec![],
                vec!["OpenAI".into(), "opencode-zen/*".into()],
                false, false, false, None, None, false, None,
            )
            .unwrap();
        assert_eq!(scoped.allowed_providers, vec!["openai", "opencode"]);
        assert!(store.admits_model(&scoped, "openai/gpt-x", false));
        assert!(!store.admits_model(&scoped, "anthropic/claude-x", false));
        assert!(store.admits_provider(&scoped, "openai"));
        assert!(!store.admits_provider(&scoped, "anthropic"));
        // Free-lane spellings are one provider.
        assert!(scoped.provider_access_allows("opencode"));
        assert!(scoped.provider_access_allows("opencode-zen"));
        // Bare/combo targets carry no provider: routing filters them.
        assert!(store.admits_model(&scoped, "some-combo", true));
        assert!(store.admits_model(&scoped, "bare-model", false));

        // Intersection with a restricted model list: the provider list
        // does not grant unlisted models of an allowed provider, and
        // the model list does not grant a disallowed provider.
        let both = store
            .try_create_scoped(
                "both", "default", Some("restricted"),
                vec!["openai/gpt-x".into(), "anthropic/claude-x".into()],
                vec!["coding".into()],
                vec!["openai".into()],
                false, false, false, None, None, false, None,
            )
            .unwrap();
        assert!(store.admits_model(&both, "openai/gpt-x", false));
        assert!(!store.admits_model(&both, "openai/gpt-y", false));
        assert!(!store.admits_model(&both, "anthropic/claude-x", false));
        assert!(!store.admits_provider(&both, "openai"), "one model is not the provider");

        // An explicitly set list binds admin keys too (never inert).
        let admin = store
            .try_create_scoped(
                "admin", "admin", Some("all"), vec![], vec![],
                vec!["openai".into()],
                false, false, false, None, None, false, None,
            )
            .unwrap();
        assert!(!store.admits_model(&admin, "anthropic/claude-x", false));
        assert!(!store.admits_provider(&admin, "anthropic"));

        // Persistence + mode switch: "all" clears model lists, never
        // the provider list; only an explicit empty list re-opens.
        let reloaded = ApiKeyStore::new(dir.path());
        assert_eq!(
            reloaded.by_key(&scoped.key).unwrap().allowed_providers,
            vec!["openai", "opencode"]
        );
        let patched = store
            .update_fields(
                &both.id,
                &serde_json::json!({"model_access_mode": "all"}),
            )
            .unwrap()
            .unwrap();
        assert!(patched.allowed_models.is_empty());
        assert_eq!(patched.allowed_providers, vec!["openai"]);
        let cleared = store
            .update_fields(&both.id, &serde_json::json!({"allowed_providers": []}))
            .unwrap()
            .unwrap();
        assert!(cleared.allowed_providers.is_empty());
        assert!(cleared.provider_access_allows("anthropic"));
    }


    #[test]
    fn salvaged_api_keys_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("api-keys.json"),
            r#"[{"id":"good","name":"g","key":"sk-good-key","enabled":true},{"id":"bad","key":123},{"id":"good","name":"dupe","key":"sk-dupe-key","enabled":true}]"#,
        )
        .unwrap();
        let store = ApiKeyStore::new(dir.path());
        assert_eq!(store.list().len(), 1);
        drop(store);
        let restarted = ApiKeyStore::new(dir.path());
        assert_eq!(restarted.list().len(), 1);
        assert_eq!(restarted.list()[0].id, "good");
        assert!(restarted.ever_configured());
    }

    #[test]
    fn loading_normalizes_pre_scoping_keys_to_all() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("api-keys.json");
        std::fs::write(
            &path,
            r#"[{"id":"legacy","name":"legacy","key":"sk-legacy","role":"default","enabled":true}]"#,
        )
        .unwrap();
        let store = ApiKeyStore::new(dir.path());
        let entry = store.by_key("sk-legacy").expect("legacy entry");
        assert_eq!(entry.model_access_mode, "all", "missing mode means all");
        assert!(store.admits_model(&entry, "any-model", false));
    }

    #[test]
    fn restricted_mode_survives_a_round_trip() {
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let created = store.create(
            "scoped2",
            "default",
            Some("restricted"),
            vec!["m1".into()],
            vec![],
            false,
            false,
            false,
            None,
            None,
            false,
            None,
        );
        let reloaded = ApiKeyStore::new(dir.path());
        let entry = reloaded.by_key(&created.key).expect("persisted entry");
        assert_eq!(entry.model_access_mode, "restricted");
        assert!(!reloaded.admits_model(&entry, "not-allowed", false));
    }

    #[test]
    fn expired_keys_do_not_authenticate() {
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let past = now_ms() - 1_000;
        let expired = store.create(
            "expired", "admin", None, vec![], vec![],
            false, false, false, None, None, false, Some(past),
        );
        assert_eq!(expired.expires_at_ms, Some(past));
        assert!(expired.is_expired_at(now_ms()));
        assert!(!expired.is_active_at(now_ms()));
        assert!(!store.matches_enabled(&expired.key), "expired key must not match");
        assert_eq!(ApiKeyStore::status_of(&expired, now_ms()), "expired");

        let live = store.create(
            "live", "default", None, vec![], vec![],
            false, false, false, None, None, false, Some(now_ms() + 60_000),
        );
        assert!(store.matches_enabled(&live.key));

        // Clearing the expiry revives the key; 0 means never expires too.
        let cleared = store
            .update_fields(&expired.id, &serde_json::json!({"expiresAtMs": null}))
            .unwrap()
            .unwrap();
        assert_eq!(cleared.expires_at_ms, None);
        assert!(store.matches_enabled(&expired.key));
        let zeroed = store
            .update_fields(&live.id, &serde_json::json!({"expiresAtMs": 0}))
            .unwrap()
            .unwrap();
        assert_eq!(zeroed.expires_at_ms, None);
    }

    #[test]
    fn by_key_resolves_only_active_keys_and_agrees_with_matches_enabled() {
        // `by_key` is the credential-resolution choke point: callers
        // scope, attribute and admit from the entry it returns, so an
        // expired/disabled/placeholder entry resolving there is a
        // bypass waiting for the first caller that forgets to
        // re-check `is_active_at` (secret-redaction owner identity
        // already did). It must agree with `matches_enabled` on
        // every shape.
        let dir = tempdir().unwrap();
        let past = now_ms() - 1_000;
        let future = now_ms() + 60_000;
        std::fs::write(
            dir.path().join("api-keys.json"),
            format!(
                r#"[
                  {{"id":"expired","name":"e","key":"sk-expired","role":"admin","enabled":true,"expires_at_ms":{past}}},
                  {{"id":"disabled","name":"d","key":"sk-disabled","role":"admin","enabled":false}},
                  {{"id":"placeholder","name":"p","key":"sk****","role":"admin","enabled":true}},
                  {{"id":"bullet","name":"b","key":"sk••","role":"admin","enabled":true}},
                  {{"id":"dupe-expired","name":"x","key":"sk-dupe","role":"admin","enabled":true,"expires_at_ms":{past}}},
                  {{"id":"dupe-live","name":"y","key":"sk-dupe","role":"default","enabled":true}},
                  {{"id":"future","name":"f","key":"sk-future","role":"default","enabled":true,"expires_at_ms":{future}}},
                  {{"id":"never","name":"n","key":"sk-never","role":"default","enabled":true}}
                ]"#
            ),
        )
        .unwrap();
        let store = ApiKeyStore::new(dir.path());
        for inactive in ["sk-expired", "sk-disabled", "sk****", "sk••", "sk-dupe"] {
            assert!(
                store.by_key(inactive).is_none(),
                "inactive key {inactive} must not resolve"
            );
            assert!(
                !store.matches_enabled(inactive),
                "inactive key {inactive} must not match"
            );
        }
        for active in ["sk-future", "sk-never"] {
            assert!(store.by_key(active).is_some(), "active key {active} resolves");
            assert!(store.matches_enabled(active), "active key {active} matches");
        }
        assert!(store.by_key("sk-absent").is_none());
        assert!(!store.matches_enabled("sk-absent"));
        // Raw rows stay reachable by id for management/diagnostics.
        assert!(store.by_id("expired").is_some());
        assert!(store.by_id("disabled").is_some());
    }

    #[test]
    fn concurrent_creates_and_touches_lose_no_keys() {
        // The old clone-persist-swap mutation let concurrent writers drop
        // each other's keys. Every created key must survive, in memory and
        // on disk, while touches race the creates.
        let dir = tempdir().unwrap();
        let store = std::sync::Arc::new(ApiKeyStore::new(dir.path()));
        let seed = store.create(
            "seed", "default", None, vec![], vec![],
            false, false, false, None, None, false, None,
        );
        let mut handles = Vec::new();
        for i in 0..8 {
            let store = store.clone();
            handles.push(std::thread::spawn(move || {
                store.create(
                    &format!("k{i}"), "default", None, vec![], vec![],
                    false, false, false, None, None, false, None,
                )
            }));
        }
        for _ in 0..4 {
            let store = store.clone();
            let key = seed.key.clone();
            let seed = seed.clone();
            handles.push(std::thread::spawn(move || {
                for _ in 0..25 {
                    store.touch(&key);
                }
                seed
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(store.list().len(), 9, "no create may be lost");
        store.flush().unwrap();
        let reloaded = ApiKeyStore::new(dir.path());
        assert_eq!(reloaded.list().len(), 9, "disk must hold every key");
        let seed_after = reloaded.by_key(&seed.key).unwrap();
        assert_eq!(seed_after.total_requests, 0, "auth touches never count as requests");
        assert!(seed_after.last_used_at_ms.is_some(), "touch still stamps last use");
    }

    #[test]
    fn a_failed_persist_is_an_error_and_rolls_back() {
        // api-keys.json as a directory: the atomic rename cannot land.
        let dir = tempdir().unwrap();
        std::fs::create_dir(dir.path().join("api-keys.json")).unwrap();
        let store = ApiKeyStore::new(dir.path());
        let err = store
            .try_create(
                "x", "default", None, vec![], vec![],
                false, false, false, None, None, false, None,
            )
            .expect_err("persist failure must not report success");
        assert!(err.contains("persist"), "{err}");
        assert!(store.list().is_empty(), "the un-persisted key is rolled back");
    }

    #[test]
    fn touch_counters_persist_throttled_and_on_flush() {
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let created = store.create(
            "t", "default", None, vec![], vec![],
            false, false, false, None, None, false, None,
        );
        // Pretend a touch persist just happened: the next touch must update
        // memory only, not rewrite the secret file.
        store.last_touch_persist_attempt_ms.store(
            now_ms() as u64,
            std::sync::atomic::Ordering::SeqCst,
        );
        store.touch(&created.key);
        store.record_request(&created.id);
        let on_disk = ApiKeyStore::new(dir.path());
        assert_eq!(
            on_disk.by_key(&created.key).unwrap().total_requests,
            0,
            "throttled counters stay off disk"
        );
        store.flush().unwrap();
        let on_disk = ApiKeyStore::new(dir.path());
        assert_eq!(
            on_disk.by_key(&created.key).unwrap().total_requests,
            1,
            "one logged request counts once; the auth touch does not"
        );
    }

    #[test]
    fn real_passwords_are_pbkdf2_and_legacy_records_upgrade_on_login() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("correct horse battery".into()));
        let on_disk: DashboardAuth = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("dashboard-auth.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(on_disk.kdf.as_deref(), Some(PASSWORD_KDF));
        assert_eq!(on_disk.kdf_iterations, Some(PASSWORD_PBKDF2_ITERATIONS));
        assert!(!on_disk.default_password);
        assert!(auth.verify("correct horse battery"));
        assert!(!auth.verify("wrong horse"));

        // Legacy single-sha256 record: verifies once, then disk is PBKDF2.
        let dir2 = tempdir().unwrap();
        let salt = "0123456789abcdef".to_string();
        let legacy = DashboardAuth {
            password_sha256: hash_with_salt("legacy-password", &salt),
            salt,
            created_at_ms: 1,
            kdf: None,
            kdf_iterations: None,
            default_password: false,
            redacted_placeholder: false,
        };
        std::fs::write(
            dir2.path().join("dashboard-auth.json"),
            serde_json::to_string(&legacy).unwrap(),
        )
        .unwrap();
        let auth2 = AuthStore::new(dir2.path(), None);
        assert!(!auth2.is_default_password());
        // KDF upgrade is try-gated and skips while a parallel
        // test holds the process-global writer gate; retry the
        // login until the upgrade lands (bounded).
        for _ in 0..200 {
            assert!(auth2.login("legacy-password").is_some());
            let doc: DashboardAuth = serde_json::from_str(
                &std::fs::read_to_string(dir2.path().join("dashboard-auth.json")).unwrap(),
            )
            .unwrap();
            if doc.kdf.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let upgraded: DashboardAuth = serde_json::from_str(
            &std::fs::read_to_string(dir2.path().join("dashboard-auth.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(upgraded.kdf.as_deref(), Some(PASSWORD_KDF), "legacy hash upgraded");
        assert!(auth2.verify("legacy-password"));
    }

    #[test]
    fn test_login_with_default_password() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), None);
        assert!(auth.is_default_password(), "a fresh deployment starts on the default");
        assert!(auth.login("CHANGEME").is_some(), "Login should succeed with CHANGEME");
        // and the rate limiter bounds how fast that default can be guessed
        let ip = "198.51.100.1".parse().unwrap();
        for _ in 0..6 {
            auth.record_failed_login(ip, 1_000_000);
        }
        assert!(
            !auth.login_allowed(ip, 1_000_001),
            "six failed attempts must lock the address out"
        );
        assert!(
            auth.login_allowed("198.51.100.2".parse().unwrap(), 1_000_001),
            "the lock is per address"
        );
    }

    #[test]
    fn test_login_with_custom_password() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("custom123".into()));
        let result = auth.login("custom123");
        assert!(result.is_some(), "Login should succeed with custom password");
    }

    #[test]
    fn password_change_revokes_other_sessions() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("first-password".into()));
        let keeper = auth.login("first-password").unwrap();
        let other = auth.login("first-password").unwrap();
        auth.change_password("second-password", Some(&keeper), auth.record_generation()).unwrap();
        assert!(auth.session_valid(&keeper), "the changing session survives");
        assert!(!auth.session_valid(&other), "other sessions die with the old password");
        assert!(auth.login("first-password").is_none());
        assert!(auth.login("second-password").is_some());
    }

    #[test]
    fn external_password_reset_revokes_sessions() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), Some("first-password".into()));
        let token = auth.login("first-password").unwrap();
        assert!(auth.session_valid(&token));
        // `omniroute reset-password` rewrites the record behind our back.
        reset_password(dir.path(), "reset-password").unwrap();
        assert!(auth.verify("reset-password"), "the new record is picked up");
        assert!(!auth.session_valid(&token), "sessions from before the reset are revoked");
    }

    #[test]
    fn successful_login_clears_the_failure_counter() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), None);
        let ip = "198.51.100.9".parse().unwrap();
        for _ in 0..4 {
            auth.record_failed_login(ip, 1_000_000);
        }
        auth.record_successful_login(ip);
        for _ in 0..4 {
            auth.record_failed_login(ip, 1_000_001);
        }
        assert!(auth.login_allowed(ip, 1_000_002), "counter restarted after success");
        auth.record_failed_login(ip, 1_000_003);
        assert!(!auth.login_allowed(ip, 1_000_004), "fifth failure locks");
        // The lock runs from the tripping failure, not the burst start.
        assert!(!auth.login_allowed(ip, 1_000_003 + 14 * 60 * 1000));
        assert!(auth.login_allowed(ip, 1_000_003 + 16 * 60 * 1000));
    }

    #[test]
    fn reconfirm_failures_throttle_and_reset_on_success() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), None);
        for _ in 0..4 {
            auth.record_failed_reconfirm(1_000_000);
        }
        assert!(auth.reconfirm_allowed(1_000_001));
        auth.record_successful_reconfirm();
        for _ in 0..5 {
            auth.record_failed_reconfirm(1_000_002);
        }
        assert!(!auth.reconfirm_allowed(1_000_003), "fifth failure locks");
        assert!(auth.reconfirm_allowed(1_000_002 + 16 * 60 * 1000), "lock expires");
        // Checking an unseen login address creates no entry to grow.
        let ip = "198.51.100.77".parse().unwrap();
        assert!(auth.login_allowed(ip, 1_000_000));
        assert!(auth.login_lockout.lock().unwrap().attempts.is_empty());
    }

    #[test]
    fn test_login_wrong_password() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), None);
        let result = auth.login("wrong");
        assert!(result.is_none(), "Login should fail with wrong password");
    }

    #[test]
    fn verify_guard_releases_slot_on_panic() {
        // Handlers paired begin/end manually: a panic in between leaked
        // the slot, and four leaks saturated the shared cap permanently
        // (every login/reconfirm/change-password 429 until restart).
        // The RAII guard must release on unwind.
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), None);
        let _first = auth.try_begin_verify_guard().unwrap();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = auth.try_begin_verify_guard().unwrap();
            panic!("simulated handler panic");
        }));
        assert!(panicked.is_err());
        // Only the guard taken above the panic remains held.
        let held: Vec<_> = (0..3)
            .map(|_| auth.try_begin_verify_guard().unwrap())
            .collect();
        assert!(auth.try_begin_verify_guard().is_none());
        drop(held);
        assert!(auth.try_begin_verify_guard().is_some());
    }

    #[test]
    fn spend_limits_enforce_and_roll_over() {
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let created = store.create(
            "capped", "default", Some("all"), vec![], vec![],
            false, false, false, Some(1.0), Some(2.0), false, None,
        );
        let now = now_ms();
        assert!(created.spend_limit_exceeded(now).is_none());
        store.record_spend(&created.id, Some(0.6));
        let after = store.by_id(&created.id).unwrap();
        assert!(after.spend_limit_exceeded(now).is_none());
        assert!((after.cost_usd - 0.6).abs() < 1e-9);
        store.record_spend(&created.id, Some(0.5));
        let capped = store.by_id(&created.id).unwrap();
        assert_eq!(capped.spend_limit_exceeded(now), Some("daily"));
        // Tomorrow the daily window rolls; weekly still counts.
        let tomorrow = now + 86_400_000;
        assert!(capped.spend_limit_exceeded(tomorrow).is_none()
            || capped.spend_limit_exceeded(tomorrow) == Some("weekly"));
        // Unpriced responses are counted, not silently free.
        store.record_spend(&created.id, None);
        assert_eq!(store.by_id(&created.id).unwrap().unpriced_requests, 1);
        // PATCH can clear a limit and toggle noLog.
        let patched = store
            .update_fields(
                &created.id,
                &serde_json::json!({"dailyUsageLimitUsd": null, "noLog": true}),
            )
            .unwrap()
            .unwrap();
        assert!(patched.daily_usage_limit_usd.is_none());
        assert!(patched.no_log);
        assert!(patched.usage_limit_enabled, "weekly limit remains");
    }

    #[test]
    fn block4_spend_touch_flush_wait_for_restore_writer_gate() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // B2: spend/touch/flush snapshots must not land between a
        // restore's file write and its reload. While the gate is
        // held they wait; after it they apply to the restored set.
        let dir = tempdir().unwrap();
        let store = std::sync::Arc::new(ApiKeyStore::new(dir.path()));
        let created = store.create(
            "capped", "default", Some("all"), vec![], vec![],
            false, false, false, Some(100.0), None, false, None,
        );
        let gate = crate::server::backup::restore_writer_gate();
        let (tx, rx) = std::sync::mpsc::channel();
        let writer = {
            let store = store.clone();
            let id = created.id.clone();
            let key = created.key.clone();
            std::thread::spawn(move || {
                store.record_spend(&id, Some(0.5));
                store.touch(&key);
                store.record_request(&id);
                store.flush().unwrap();
                let _ = tx.send(());
            })
        };
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(500)).is_err(),
            "spend/touch/flush must wait out a restore in flight"
        );
        // Simulate restore + reload under the gate: restored ledger
        // starts at 10.0, and the waiting writers must charge it,
        // not resurrect the pre-restore snapshot over it.
        let mut restored = store.list();
        restored[0].cost_usd = 10.0;
        restored[0].daily_spent_usd = 10.0;
        std::fs::write(
            dir.path().join("api-keys.json"),
            serde_json::to_string_pretty(&restored).unwrap(),
        )
        .unwrap();
        store.reload();
        drop(gate);
        rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap();
        writer.join().unwrap();
        let after = store.by_id(&created.id).unwrap();
        assert!((after.cost_usd - 10.5).abs() < 1e-9, "cost {}", after.cost_usd);
        assert_eq!(after.total_requests, 1);
        let on_disk = ApiKeyStore::new(dir.path());
        let disk = on_disk.by_id(&created.id).unwrap();
        assert!((disk.cost_usd - 10.5).abs() < 1e-9, "disk cost {}", disk.cost_usd);
    }

    #[test]
    fn concurrent_record_spend_loses_nothing() {
        let dir = tempdir().unwrap();
        let store = std::sync::Arc::new(ApiKeyStore::new(dir.path()));
        let created = store.create(
            "capped", "default", Some("all"), vec![], vec![],
            false, false, false, Some(100.0), None, false, None,
        );
        let mut handles = Vec::new();
        for _ in 0..8 {
            let store = store.clone();
            let id = created.id.clone();
            handles.push(std::thread::spawn(move || {
                for _ in 0..25 {
                    store.record_spend(&id, Some(0.01));
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let after = store.by_id(&created.id).unwrap();
        assert!(
            (after.daily_spent_usd - 2.0).abs() < 1e-9,
            "every concurrent charge must land, got {}",
            after.daily_spent_usd
        );
        // Capped ledger persists immediately: a reload sees it all.
        let reloaded = ApiKeyStore::new(dir.path());
        let disk = reloaded.by_id(&created.id).unwrap();
        assert!((disk.daily_spent_usd - 2.0).abs() < 1e-9);
    }

    #[test]
    fn uncapped_spend_persists_throttled_not_per_response() {
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let created = store.create(
            "uncapped",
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
        // Pretend a spend persist just happened: the next charges are
        // bookkeeping and must stay off disk until flush.
        store.last_spend_persist_attempt_ms.store(
            now_ms() as u64,
            std::sync::atomic::Ordering::SeqCst,
        );
        store.record_spend(&created.id, Some(0.5));
        store.record_spend(&created.id, Some(0.0)); // no-op
        assert!((store.by_id(&created.id).unwrap().cost_usd - 0.5).abs() < 1e-9);
        let reloaded = ApiKeyStore::new(dir.path());
        assert_eq!(
            reloaded.by_id(&created.id).unwrap().cost_usd,
            0.0,
            "throttled spend stays off disk"
        );
        store.flush().unwrap();
        let reloaded = ApiKeyStore::new(dir.path());
        assert!(
            (reloaded.by_id(&created.id).unwrap().cost_usd - 0.5).abs() < 1e-9,
            "flush persists the ledger"
        );
    }

    #[test]
    fn roxy_corrupt_api_keys_fail_closed_and_quarantine() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("api-keys.json"), "{not json").unwrap();
        let store = ApiKeyStore::new(dir.path());
        assert!(store.ever_configured(), "corrupt keys count as configured");
        assert!(store.load_error().is_some());
        assert!(!dir.path().join("api-keys.json").exists(), "corrupt file quarantined");
        let quarantined = std::fs::read_dir(dir.path()).unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().contains(".corrupt-"));
        assert!(quarantined);
        // Creating a key must not destroy the quarantined bytes and works.
        let created = store.create("k", "default", Some("all"), vec![], vec![],
            false, false, false, None, None, false, None);
        assert!(store.by_key(&created.key).is_some());
    }

    #[test]
    fn roxy_disabling_all_keys_does_not_reopen() {
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        assert!(!store.ever_configured());
        let created = store.create("k", "default", Some("all"), vec![], vec![],
            false, false, false, None, None, false, None);
        store.update_fields(&created.id, &serde_json::json!({"enabled": false})).unwrap();
        assert!(store.ever_configured());
        assert!(!store.matches_enabled(&created.key), "disabled key must not authenticate");
        let reloaded = ApiKeyStore::new(dir.path());
        assert!(reloaded.ever_configured(), "disabled-only store stays configured after restart");
    }

    #[test]
    fn roxy_corrupt_dashboard_auth_never_resurrects_changeme() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("dashboard-auth.json"), "garbage").unwrap();
        let auth = AuthStore::new(dir.path(), None);
        assert!(auth.load_error().is_some());
        assert!(!auth.verify("CHANGEME"));
        assert!(!auth.is_default_password());
        // Next boot: persisted locked record, still no CHANGEME.
        let auth2 = AuthStore::new(dir.path(), None);
        assert!(!auth2.verify("CHANGEME"));
    }

    #[test]
    fn corrupt_auth_503_names_reset_and_clears_on_recovery() {
        // Env password at boot is a working credential: no stale 503.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("dashboard-auth.json"), "garbage").unwrap();
        let auth = AuthStore::new(dir.path(), Some("env-password".into()));
        assert!(auth.load_error().is_none(), "{:?}", auth.load_error());
        assert!(auth.verify("env-password"));

        // Without env: locked, and the error names the recovery.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("dashboard-auth.json"), "garbage").unwrap();
        let auth = AuthStore::new(dir.path(), None);
        let err = auth.load_error().expect("corrupt record locks login");
        assert!(err.contains("omniroute reset-password"), "{err}");
        // External reset-password while running clears the lock
        // without a restart.
        reset_password(dir.path(), "recovered-password").unwrap();
        assert!(auth.verify("recovered-password"));
        assert!(auth.load_error().is_none(), "{:?}", auth.load_error());
    }

    #[test]
    fn roxy_crafted_auth_record_rejected() {
        let mut rec = DashboardAuth {
            salt: "s".into(),
            password_sha256: "0".repeat(64),
            created_at_ms: 0,
            default_password: false,
            redacted_placeholder: false,
            kdf: Some("argon2".into()),
            kdf_iterations: Some(1),
        };
        assert!(rec.validate().is_err(), "unknown kdf fails closed");
        rec.kdf = Some(PASSWORD_KDF.into());
        rec.kdf_iterations = Some(50_000_000);
        assert!(rec.validate().is_err(), "iteration clamp");
        rec.kdf_iterations = Some(600_000);
        assert!(rec.validate().is_ok());
    }

    #[test]
    fn roxy_model_scope_wildcards() {
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let created = store.create("k", "default", Some("restricted"),
            vec!["openai/gpt-x".into()], vec![],
            false, false, false, None, None, false, None);
        let entry = store.by_id(&created.id).unwrap();
        assert!(store.admits_model(&entry, "openai/gpt-x", false));
        assert!(!store.admits_model(&entry, "openai/gpt-y", false));
        assert!(!store.admits_provider(&entry, "openai"), "one model is not provider-wide");
        let created2 = store.create("k2", "default", Some("restricted"),
            vec!["openai/*".into()], vec![],
            false, false, false, None, None, false, None);
        let entry2 = store.by_id(&created2.id).unwrap();
        assert!(store.admits_provider(&entry2, "openai"));
        assert!(store.admits_model(&entry2, "openai/anything", false));
    }

    #[test]
    fn spend_reservation_blocks_concurrent_burst_and_unpriced() {
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let created = store.create(
            "capped", "default", Some("all"), vec![], vec![],
            false, false, false, Some(1.0), None, false, None,
        );
        let first = store.try_reserve_spend(&created.id, Some(0.6)).unwrap();
        assert!(first.is_some());
        // Second concurrent reservation would cross the cap.
        assert_eq!(
            store.try_reserve_spend(&created.id, Some(0.6)).unwrap_err(),
            "daily"
        );
        // Unpriced under a positive cap refuses.
        assert_eq!(
            store.try_reserve_spend(&created.id, None).unwrap_err(),
            "unpriced"
        );
        drop(first);
        assert!(store.try_reserve_spend(&created.id, Some(0.6)).unwrap().is_some());
    }

    #[test]
    fn zero_cap_blocks_unpriced_and_field_agrees() {
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let created = store.create(
            "zero-capped",
            "default",
            Some("all"),
            vec![],
            vec![],
            false,
            false,
            false,
            Some(0.0),
            None,
            false,
            None,
        );
        let entry = store.by_id(&created.id).unwrap();
        assert!(entry.unpriced_blocked(), "a zero cap is a cap in force");
        assert_eq!(
            store.try_reserve_spend(&created.id, None).unwrap_err(),
            "unpriced"
        );
        // Weekly zero cap: same verdict.
        let created = store.create(
            "zero-weekly",
            "default",
            Some("all"),
            vec![],
            vec![],
            false,
            false,
            false,
            None,
            Some(0.0),
            false,
            None,
        );
        assert!(store.by_id(&created.id).unwrap().unpriced_blocked());
        assert_eq!(
            store.try_reserve_spend(&created.id, None).unwrap_err(),
            "unpriced"
        );
        // No caps at all: not blocked, unpriced passes.
        let created = store.create(
            "uncapped", "default", Some("all"), vec![], vec![],
            false, false, false, None, None, false, None,
        );
        assert!(!store.by_id(&created.id).unwrap().unpriced_blocked());
        assert!(store
            .try_reserve_spend(&created.id, None)
            .unwrap()
            .is_none());
        // Limits toggled off: field and enforcement both stand down.
        let mut entry = store.by_id(&created.id).unwrap();
        entry.usage_limit_enabled = false;
        assert!(!entry.unpriced_blocked());
    }

    #[test]
    fn spend_window_does_not_roll_backward() {
        let dir = tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let created = store.create(
            "capped", "default", Some("all"), vec![], vec![],
            false, false, false, Some(1.0), None, false, None,
        );
        store.record_spend(&created.id, Some(0.9));
        let entry = store.by_id(&created.id).unwrap();
        // Yesterday's view must not reset today's ledger.
        let (daily, _) = entry.spend_view(now_ms().saturating_sub(86_400_000));
        assert!((daily - 0.9).abs() < 1e-9, "{daily}");
    }

}

#[cfg(test)]
mod g4_lockout_tests {
    use super::*;

    fn fresh_auth() -> (tempfile::TempDir, AuthStore) {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), None);
        (dir, auth)
    }

    #[test]
    fn reserve_is_atomic_under_parallel_burst() {
        let (_dir, auth) = fresh_auth();
        let auth = std::sync::Arc::new(auth);
        let identity = LoginIdentity::Ip("203.0.113.9".parse().unwrap());
        let admitted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut threads = Vec::new();
        for _ in 0..30 {
            let auth = auth.clone();
            let admitted = admitted.clone();
            threads.push(std::thread::spawn(move || {
                if auth.reserve_login_attempt(identity, 1_000_000, false).is_ok() {
                    admitted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(
            admitted.load(std::sync::atomic::Ordering::SeqCst),
            LOGIN_MAX_FAILS as usize,
            "exactly the threshold is admitted, no overshoot"
        );
    }

    #[test]
    fn garbage_and_rotating_buckets_never_lock_the_operator() {
        let (_dir, auth) = fresh_auth();
        let now = 1_000_000;
        let operator = LoginIdentity::Ip("127.0.0.1".parse().unwrap());
        // Garbage forwarded identities lock their own bucket only.
        for _ in 0..LOGIN_MAX_FAILS {
            assert!(auth.reserve_login_attempt(LoginIdentity::UnparseableProxy, now, false).is_ok());
        }
        assert!(auth.reserve_login_attempt(LoginIdentity::UnparseableProxy, now, false).is_err());
        assert!(auth.reserve_login_attempt(operator, now, true).is_ok());
        auth.record_successful_login_identity(operator, true);
        // Rotating valid identities share the global ceiling; the
        // operator lane stays exempt from that bucket.
        let (_dir2, auth) = fresh_auth();
        for i in 0..LOGIN_GLOBAL_MAX_FAILS {
            let identity = LoginIdentity::Ip(
                format!("198.51.100.{}", i + 1).parse().unwrap(),
            );
            assert!(auth.reserve_login_attempt(identity, now, false).is_ok(), "{i}");
        }
        let next = LoginIdentity::Ip("198.51.101.1".parse().unwrap());
        assert!(auth.reserve_login_attempt(next, now, false).is_err(), "global ceiling");
        assert!(auth.reserve_login_attempt(operator, now, true).is_ok(), "operator exempt");
    }

    #[test]
    fn release_and_success_settle_reservations() {
        let (_dir, auth) = fresh_auth();
        let now = 1_000_000;
        let identity = LoginIdentity::Ip("203.0.113.9".parse().unwrap());
        // Released attempts (never verified) do not accumulate.
        for _ in 0..10 {
            assert!(auth.reserve_login_attempt(identity, now, false).is_ok());
            auth.release_login_attempt(identity, false);
        }
        // Four failures, then a success: counter clears, and the
        // provisional global count is refunded.
        for _ in 0..4 {
            assert!(auth.reserve_login_attempt(identity, now, false).is_ok());
        }
        assert!(auth.reserve_login_attempt(identity, now, false).is_ok());
        auth.record_successful_login_identity(identity, false);
        for _ in 0..LOGIN_MAX_FAILS {
            assert!(auth.reserve_login_attempt(identity, now, false).is_ok());
        }
        assert!(auth.reserve_login_attempt(identity, now, false).is_err());
    }
}

#[cfg(test)]
mod rotate_race_tests {
    use super::*;

    #[test]
    fn parallel_rotate_loser_conflicts_instead_of_minting_a_dead_secret() {
        let dir = tempfile::tempdir().unwrap();
        let store = ApiKeyStore::new(dir.path());
        let created = store
            .try_create("k", "user", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        // Simulate the winner still being in flight.
        store
            .rotate_in_flight
            .lock()
            .unwrap()
            .insert(created.id.clone(), None);
        assert!(matches!(
            store.rotate(&created.id),
            Err(RotateError::Conflict)
        ));
        // The live secret is untouched by the losing attempt.
        assert!(store.matches_enabled(&created.key));
        store
            .rotate_in_flight
            .lock()
            .unwrap()
            .remove(&created.id);
        let rotated = store.rotate(&created.id).unwrap().unwrap();
        assert_ne!(rotated.key, created.key);
        assert!(store.matches_enabled(&rotated.key));
        assert!(!store.matches_enabled(&created.key));
        assert!(
            matches!(store.rotate(&created.id), Err(RotateError::Conflict)),
            "sequentialised racer inside the grace window loses with 409"
        );
        assert!(store.matches_enabled(&rotated.key), "loser minted nothing");
        let later = std::time::Instant::now() + std::time::Duration::from_secs(6);
        let rotated_again = store.rotate_at(&created.id, later).unwrap().unwrap();
        assert!(store.matches_enabled(&rotated_again.key));
        assert!(!store.matches_enabled(&rotated.key));
        assert!(store.rotate("key_missing").unwrap().is_none());
    }

    #[test]
    fn ten_parallel_rotates_have_exactly_one_winner() {
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(ApiKeyStore::new(dir.path()));
        let created = store
            .try_create("k", "user", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(10));
        let handles: Vec<_> = (0..10)
            .map(|_| {
                let store = store.clone();
                let barrier = barrier.clone();
                let id = created.id.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    store.rotate(&id)
                })
            })
            .collect();
        let mut winners = Vec::new();
        let mut conflicts = 0;
        for handle in handles {
            match handle.join().unwrap() {
                Ok(Some(entry)) => winners.push(entry),
                Err(RotateError::Conflict) => conflicts += 1,
                other => panic!("unexpected rotate outcome: {other:?}"),
            }
        }
        assert_eq!(winners.len(), 1);
        assert_eq!(conflicts, 9);
        assert!(store.matches_enabled(&winners[0].key));
    }
}
