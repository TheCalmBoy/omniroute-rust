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
        self.enabled && !self.is_expired_at(now)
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
    pub fn spend_limit_exceeded(&self, now_ms: u128) -> Option<&'static str> {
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
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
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
        };
    }
    DashboardAuth {
        password_sha256: pbkdf2_hex(password, &salt, PASSWORD_PBKDF2_ITERATIONS),
        salt,
        created_at_ms: now_ms(),
        kdf: Some(PASSWORD_KDF.to_string()),
        kdf_iterations: Some(PASSWORD_PBKDF2_ITERATIONS),
        default_password: false,
    }
}

impl DashboardAuth {
    fn verify_password(&self, password: &str) -> bool {
        let candidate = match self.kdf.as_deref() {
            Some(PASSWORD_KDF) => pbkdf2_hex(
                password,
                &self.salt,
                self.kdf_iterations.unwrap_or(PASSWORD_PBKDF2_ITERATIONS),
            ),
            // Legacy record (or the CHANGEME default): single salted sha256.
            _ => hash_with_salt(password, &self.salt),
        };
        crate::constant_time_eq(&self.password_sha256, &candidate)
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
        !self.default_password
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

pub struct AuthStore {
    pub record: RwLock<DashboardAuth>,
    /// session token → expiry ms
    pub sessions: dashmap::DashMap<String, u128>,
    /// true when dashboard login is required (always, post-bootstrap)
    pub login_enabled: bool,
    record_data_dir: Option<std::path::PathBuf>,
    /// per-IP login attempt counter; None means unlimited (tests).
    login_attempts: std::sync::Mutex<std::collections::HashMap<std::net::IpAddr, (u32, u128)>>,
    /// failed password re-confirmations (sensitive settings changes):
    /// (count, window start). One global counter: re-confirmation already
    /// requires a live session, so the guesser is a hijacked session, and
    /// locking the gate briefly costs the operator one wait.
    reconfirm_failures: std::sync::Mutex<(u32, u128)>,
}

impl AuthStore {
    /// Bootstrap: `OMNIROUTE_ADMIN_PASSWORD` env wins; otherwise the default
    /// password is "CHANGEME" until changed. The hash persists to
    /// `$DATA_DIR/dashboard-auth.json`.
    pub fn new(data_dir: &std::path::Path, admin_password_env: Option<String>) -> Self {
        let path = data_dir.join("dashboard-auth.json");
        let _ = std::fs::create_dir_all(data_dir);
        let existing = match std::fs::read_to_string(&path) {
            Ok(t) => match serde_json::from_str::<DashboardAuth>(&t) {
                Ok(rec) => Some(rec),
                Err(e) => {
                    // Falling through to CHANGEME on a corrupt record is a
                    // silent credential reset; say so loudly.
                    tracing::warn!(path = %path.display(), error = %e,
                        "dashboard-auth.json is corrupt; falling back to the CHANGEME default (loopback only) until the password is reset");
                    eprintln!("[DASHBOARD] WARNING: {} is corrupt ({e}); default password restored until reset", path.display());
                    None
                }
            },
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!(path = %path.display(), error = %e,
                    "dashboard-auth.json cannot be read; falling back to the CHANGEME default (loopback only)");
                None
            }
            Err(_) => None,
        };

        let mut using_default = false;
        let record = match admin_password_env.filter(|p| !p.is_empty()) {
            Some(pw) => Some(hashed(&pw)),
            None => existing,
        };
        let record = match record {
            Some(r) => r,
            None => {
                // First deployment: the documented default "CHANGEME".
                //
                // A random password was tried here and reverted: it was
                // printed once to stderr, so an operator who missed the log
                // line was locked out permanently with no way to recover. The
                // default is guessable, but it is *recoverable* — the
                // dashboard prompts for a change, `OMNIROUTE_ADMIN_PASSWORD`
                // overrides it at boot, and the login rate limiter bounds
                // guessing.
                using_default = true;
                hashed(CHANGEME)
            }
        };
        // The record holds the admin password hash — same rule as the other
        // credential stores: never world-readable, not even briefly.
        if let Err(e) = crate::write_secret_file(
            &path,
            &serde_json::to_string_pretty(&record).unwrap_or_default(),
        ) {
            tracing::warn!(path = %path.display(), error = %e,
                "failed to persist dashboard auth record; password will not survive restart");
            eprintln!("[DASHBOARD] WARNING: failed to persist {}: {e}", path.display());
        }
        if using_default {
            eprintln!(
                "[DASHBOARD] default admin password is \"CHANGEME\" — change it at /dashboard (Settings) or via OMNIROUTE_ADMIN_PASSWORD + restart"
            );
        }
        Self {
            record: RwLock::new(record),
            sessions: dashmap::DashMap::new(),
            login_enabled: true,
            record_data_dir: Some(data_dir.to_path_buf()),
            login_attempts: std::sync::Mutex::new(std::collections::HashMap::new()),
            reconfirm_failures: std::sync::Mutex::new((0, 0)),
        }
    }

    /// Fresh record: prefer what is on disk (so `omniroute reset-password`, or a
    /// manual edit, takes effect without restarting), fall back to the cache.
    fn current_record(&self) -> DashboardAuth {
        if let Some(dir) = &self.record_data_dir {
            if let Ok(t) = std::fs::read_to_string(dir.join("dashboard-auth.json")) {
                if let Ok(rec) = serde_json::from_str::<DashboardAuth>(&t) {
                    let cached = self.record.read().unwrap_or_else(|e| e.into_inner());
                    if cached.salt != rec.salt
                        || cached.password_sha256 != rec.password_sha256
                        || cached.kdf != rec.kdf
                        || cached.kdf_iterations != rec.kdf_iterations
                    {
                        drop(cached);
                        *self.record.write().unwrap_or_else(|e| e.into_inner()) = rec.clone();
                        // The password changed outside this process
                        // (`omniroute reset-password`, a restore, a manual
                        // edit): sessions minted under the old password must
                        // not survive it, or a reset would not evict a
                        // hijacked session.
                        self.sessions.clear();
                    }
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

    pub fn verify(&self, password: &str) -> bool {
        let rec = self.current_record();
        if !rec.verify_password(password) {
            return false;
        }
        // Legacy/weak-KDF record verified: upgrade in place now that the
        // plaintext is at hand, so the weak hash leaves disk.
        if rec.needs_kdf_upgrade() {
            let upgraded = hashed(password);
            // Hold the record lock across disk+cache update: otherwise a
            // concurrent current_record() sees disk != cache, treats our
            // own upgrade as an external reset, and clears all sessions.
            let mut cache = self.record.write().unwrap_or_else(|e| e.into_inner());
            if cache.password_sha256 != rec.password_sha256 || cache.salt != rec.salt {
                return true; // another verify already upgraded/changed it
            }
            if let Some(dir) = &self.record_data_dir {
                if let Err(e) = crate::write_secret_file(
                    &dir.join("dashboard-auth.json"),
                    &serde_json::to_string_pretty(&upgraded).unwrap_or_default(),
                ) {
                    tracing::warn!(error = %e,
                        "failed to persist PBKDF2-upgraded dashboard auth record");
                }
            }
            *cache = upgraded;
        }
        true
    }

    /// Change the admin password and persist the hash.
    ///
    /// Every existing session except `keep_session` (the one performing the
    /// change) is revoked: rotating the password is the recovery move for a
    /// leaked session, so the leaked token must die with the old password
    /// instead of living out its 7-day TTL.
    pub fn change_password(&self, new_password: &str, keep_session: Option<&str>) {
        let rec = hashed(new_password);
        // Same lock discipline as the KDF upgrade: disk and cache move
        // together so current_record() cannot mistake this for an
        // external reset and clear the keeper session too.
        let mut cache = self.record.write().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = &self.record_data_dir {
            if let Err(e) = crate::write_secret_file(
                &dir.join("dashboard-auth.json"),
                &serde_json::to_string_pretty(&rec).unwrap_or_default(),
            ) {
                // In-memory password changed but disk did not: a restart
                // silently reverts it. Never swallow that.
                tracing::warn!(error = %e,
                    "failed to persist changed dashboard password; it will revert on restart");
                eprintln!("[DASHBOARD] WARNING: password change not persisted ({e}); it will revert on restart");
            }
        }
        *cache = rec;
        drop(cache);
        self.sessions
            .retain(|token, _| Some(token.as_str()) == keep_session);
    }

    /// Login → session token valid for 7 days.
    /// Login attempt allowed? Rate-limited per IP: 5 failures within 15
    /// minutes locks the IP out for 15 minutes. A successful login resets
    /// the counter, so a legitimate user who fat-fingers the password a few
    /// times is not locked out.
    pub fn login_allowed(&self, ip: std::net::IpAddr, now_ms: u128) -> bool {
        const WINDOW_MS: u128 = 15 * 60 * 1000;
        const MAX_FAILS: u32 = 5;
        const LOCK_MS: u128 = 15 * 60 * 1000;
        let mut map = self.login_attempts.lock().unwrap_or_else(|e| e.into_inner());
        // Only failures create entries: checking an unseen address must not
        // grow the map, or rotating source addresses grow it without limit.
        let Some(entry) = map.get_mut(&ip) else {
            return true;
        };
        if now_ms.saturating_sub(entry.1) > WINDOW_MS {
            *entry = (0, now_ms);
        }
        if entry.0 >= MAX_FAILS {
            if now_ms.saturating_sub(entry.1) < LOCK_MS {
                return false;
            }
            *entry = (0, now_ms);
        }
        true
    }

    /// Password re-confirmation allowed? Same shape as the login lockout:
    /// 5 wrong confirmations within 15 minutes lock the gate for 15
    /// minutes from the tripping failure.
    pub fn reconfirm_allowed(&self, now_ms: u128) -> bool {
        const WINDOW_MS: u128 = 15 * 60 * 1000;
        const MAX_FAILS: u32 = 5;
        let mut failures = self
            .reconfirm_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if failures.0 >= MAX_FAILS && now_ms.saturating_sub(failures.1) < WINDOW_MS {
            return false;
        }
        if now_ms.saturating_sub(failures.1) > WINDOW_MS {
            *failures = (0, now_ms);
        }
        true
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

    /// Record a failed login attempt for `ip`.
    pub fn record_failed_login(&self, ip: std::net::IpAddr, now_ms: u128) {
        const WINDOW_MS: u128 = 15 * 60 * 1000;
        const MAX_FAILS: u32 = 5;
        let mut map = self.login_attempts.lock().unwrap_or_else(|e| e.into_inner());
        // Bound the map: an attacker rotating source addresses must not grow
        // it without limit. Entries whose window has passed carry no lock.
        map.retain(|_, (_, start)| now_ms.saturating_sub(*start) <= WINDOW_MS);
        let entry = map.entry(ip).or_insert((0, now_ms));
        if now_ms.saturating_sub(entry.1) > WINDOW_MS {
            *entry = (0, now_ms);
        }
        entry.0 = entry.0.saturating_add(1);
        if entry.0 == 1 || entry.0 == MAX_FAILS {
            // The lock runs a full window from the failure that tripped it,
            // not from the first failure of the burst.
            entry.1 = now_ms;
        }
    }

    /// A successful login clears the failure counter for `ip`.
    pub fn record_successful_login(&self, ip: std::net::IpAddr) {
        let mut map = self.login_attempts.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(&ip);
    }

    pub fn login(&self, password: &str) -> Option<String> {
        if !self.verify(password) {
            return None;
        }
        Some(self.new_session())
    }

    pub fn new_session(&self) -> String {
        let token = format!("sess_{}", random_hex(32));
        let expiry = now_ms() + 7 * 24 * 3600 * 1000;
        self.sessions.insert(token.clone(), expiry);
        token
    }

    pub fn logout(&self, token: &str) {
        self.sessions.remove(token);
    }

    /// Session valid? (purges expired entries opportunistically)
    pub fn session_valid(&self, token: &str) -> bool {
        let now = now_ms();
        self.sessions.retain(|_, exp| *exp > now);
        self.sessions.get(token).map(|exp| *exp > now).unwrap_or(false)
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
    /// In-flight spend reservations per key id (USD). Admission reserves
    /// the estimated maximum so a concurrent burst cannot all pass a cap
    /// none of them has been charged for yet.
    spend_reservations: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, f64>>>,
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
        let path = data_dir.join("api-keys.json");
        let mut keys = match std::fs::read_to_string(&path) {
            Ok(t) => match serde_json::from_str::<Vec<ApiKeyEntry>>(&t) {
                Ok(keys) => keys,
                Err(e) => {
                    // Empty here can reopen inference (no keys configured
                    // = open access); that must never be silent.
                    tracing::warn!(path = %path.display(), error = %e,
                        "api-keys.json is corrupt; starting with no API keys (inference may be open)");
                    eprintln!("[SECURITY] WARNING: {} is corrupt ({e}); no API keys loaded", path.display());
                    Vec::new()
                }
            },
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!(path = %path.display(), error = %e,
                    "api-keys.json cannot be read; starting with no API keys");
                Vec::new()
            }
            Err(_) => Vec::new(),
        };
        // Older keys predate model scoping: a missing or empty mode means "all"
        // (the historical behaviour), not "restrict to nothing". Only an
        // unusable mode is corrected; a stale allow list next to `all` is
        // reported and left alone rather than silently deleted from disk.
        let mut normalized = false;
        for entry in keys.iter_mut() {
            if entry.model_access_mode != "all" && entry.model_access_mode != "restricted" {
                tracing::warn!(
                    key_id = %entry.id,
                    mode = %entry.model_access_mode,
                    "api key had an unknown model_access_mode; normalizing to \"all\""
                );
                entry.model_access_mode = "all".to_string();
                normalized = true;
            }
            if entry.model_access_mode == "all"
                && (!entry.allowed_models.is_empty() || !entry.allowed_combos.is_empty())
            {
                tracing::warn!(
                    key_id = %entry.id,
                    models = entry.allowed_models.len(),
                    combos = entry.allowed_combos.len(),
                    "api key is unrestricted but carries allow lists; keeping them (inactive)"
                );
            }
        }
        if normalized {
            Self::write_normalized(&path, &keys);
        }
        Self {
            keys: RwLock::new(keys),
            path,
            persist_state: std::sync::Mutex::new(PersistState::default()),
            generation: std::sync::atomic::AtomicU64::new(0),
            last_touch_persist_attempt_ms: std::sync::atomic::AtomicU64::new(0),
            last_spend_persist_attempt_ms: std::sync::atomic::AtomicU64::new(0),
            spend_reservations: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        }
    }

    /// Write one snapshot, unless a newer generation already reached disk.
    fn persist_snapshot(&self, keys: &[ApiKeyEntry], generation: u64) -> Result<(), String> {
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
        let mut keys = self.keys.write().unwrap_or_else(|e| e.into_inner());
        let backup = keys.clone();
        let Some(out) = apply(&mut keys) else {
            return Ok(None);
        };
        let generation = self
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        if let Err(e) = self.persist_snapshot(&keys, generation) {
            *keys = backup;
            return Err(e);
        }
        Ok(Some(out))
    }

    /// Persist pending `touch` counters now (shutdown / tests).
    pub fn flush(&self) -> Result<(), String> {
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
        _usage_limit_enabled: bool,
        daily_usage_limit_usd: Option<f64>,
        weekly_usage_limit_usd: Option<f64>,
        chaos_mode_enabled: bool,
        expires_at_ms: Option<u128>,
    ) -> Result<ApiKeyEntry, String> {
        let entry = ApiKeyEntry {
            id: format!("key_{}", random_hex(8)),
            name: if name.is_empty() { "default".into() } else { name.to_string() },
            key: format!("sk-or-{}", random_hex(32)),
            model_access_mode: model_access_mode.unwrap_or("all").into(),
            allowed_models,
            allowed_combos,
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
                keys.push(entry.clone());
                Some(entry)
            })?
            .expect("create always applies");
        Ok(entry)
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
    pub fn rotate(&self, id: &str) -> Result<Option<ApiKeyEntry>, String> {
        self.mutate(|keys| {
            let entry = keys.iter_mut().find(|x| x.id == id)?;
            entry.key = format!("sk-or-{}", random_hex(32));
            entry.last_used_at_ms = None;
            Some(entry.clone())
        })
    }

    /// Patch name / type / expiry (PATCH parity beyond `enabled`).
    pub fn update_fields(
        &self,
        id: &str,
        patch: &serde_json::Value,
    ) -> Result<Option<ApiKeyEntry>, String> {
        self.mutate(|keys| {
        let entry = keys.iter_mut().find(|x| x.id == id)?;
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
        if let Some(e) = patch.get("expiresAtMs") {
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
        // Privacy / spend fields (camelCase parity with create). A null
        // limit clears it; usageLimitEnabled is derived, never stored raw.
        if let Some(v) = patch.get("noLog").and_then(|v| v.as_bool()) {
            entry.no_log = v;
        }
        for (field, slot) in [
            ("dailyUsageLimitUsd", &mut entry.daily_usage_limit_usd),
            ("weeklyUsageLimitUsd", &mut entry.weekly_usage_limit_usd),
        ] {
            if let Some(v) = patch.get(field) {
                *slot = v.as_f64().filter(|n| n.is_finite() && *n >= 0.0);
            }
        }
        entry.usage_limit_enabled = usage_limit_enabled_marker(
            entry.daily_usage_limit_usd,
            entry.weekly_usage_limit_usd,
        );
        Some(entry.clone())
        })
    }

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
    /// or when the estimate is unknown (`None`) under a positive cap —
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
        let capped = entry.daily_usage_limit_usd.is_some()
            || entry.weekly_usage_limit_usd.is_some();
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
            let capped = entry.daily_usage_limit_usd.is_some()
                || entry.weekly_usage_limit_usd.is_some();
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

    /// Record one authenticated use. In-memory counters update on every
    /// call; the file rewrite is throttled (see
    /// [`TOUCH_PERSIST_INTERVAL_MS`]) and generation-ordered, so the hot
    /// path neither fsyncs per request nor can roll disk state back.
    pub fn touch(&self, key: &str) {
        let now = now_ms() as u64;
        let snapshot = {
            let mut keys = self.keys.write().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = keys.iter_mut().find(|x| x.key == key) else {
                return;
            };
            entry.last_used_at_ms = Some(now as u128);
            entry.total_requests += 1;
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
        let now = now_ms();
        self.keys
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|x| x.is_active_at(now) && x.key == key)
    }

    /// Does this key admit a request for `model` (a bare id or
    /// `provider/model`)? `all` mode admits everything; `restricted` matches the
    /// allow lists: a bare allow-list entry matches any provider that carries
    /// the id, a `provider/model` entry must match exactly, and combo names are
    /// checked separately against `allowed_combos`.
    pub fn admits_model(&self, entry: &ApiKeyEntry, model: &str, is_combo: bool) -> bool {
        // Fail closed: an unknown or empty mode must not read as "all".
        // (`all` and `restricted` are the only values create/update produce,
        // but hand-edited or older files can carry anything.) Admins bypass
        // every list; a restricted default key falls through to the lists.
        match entry.model_access_mode.as_str() {
            "all" => return true,
            "restricted" => {
                if entry.role == "admin" {
                    return true;
                }
            }
            _ => return entry.role == "admin",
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
        let requested = canonical_lane(&model.to_ascii_lowercase());
        entry
            .allowed_models
            .iter()
            .any(|allowed| {
                let allowed = canonical_lane(&allowed.to_ascii_lowercase());
                allowed == requested
                    || requested
                        .strip_suffix(&format!("/{allowed}"))
                        .map(|provider| !provider.is_empty())
                        .unwrap_or(false)
            })
    }

    /// Does this key admit *any* model of `provider`? Used by the provider-only
    /// passthrough paths (`x-omniroute-provider` header, audio/files): the
    /// header grants the whole provider, so an allow entry qualifies when its
    /// provider half matches — either a `provider/…` entry naming it exactly or
    /// a bare entry (which matches every provider carrying that id, and here
    /// that provider carries nothing yet, so it must not veto).
    pub fn admits_provider(&self, entry: &ApiKeyEntry, provider: &str) -> bool {
        if entry.role == "admin" || entry.model_access_mode == "all" {
            return true;
        }
        if entry.model_access_mode != "restricted" {
            return false;
        }
        entry
            .allowed_models
            .iter()
            .any(|allowed| allowed.split('/').next() == Some(provider))
    }

    pub fn by_key(&self, key: &str) -> Option<ApiKeyEntry> {
        self.keys
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|x| x.key == key)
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
        assert_eq!(seed_after.total_requests, 100, "every touch counted");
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
        let on_disk = ApiKeyStore::new(dir.path());
        assert_eq!(
            on_disk.by_key(&created.key).unwrap().total_requests,
            0,
            "throttled touch stays off disk"
        );
        store.flush().unwrap();
        let on_disk = ApiKeyStore::new(dir.path());
        assert_eq!(on_disk.by_key(&created.key).unwrap().total_requests, 1);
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
        };
        std::fs::write(
            dir2.path().join("dashboard-auth.json"),
            serde_json::to_string(&legacy).unwrap(),
        )
        .unwrap();
        let auth2 = AuthStore::new(dir2.path(), None);
        assert!(!auth2.is_default_password());
        assert!(auth2.login("legacy-password").is_some());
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
        auth.change_password("second-password", Some(&keeper));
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
        assert!(auth.login_attempts.lock().unwrap().is_empty());
    }

    #[test]
    fn test_login_wrong_password() {
        let dir = tempdir().unwrap();
        let auth = AuthStore::new(dir.path(), None);
        let result = auth.login("wrong");
        assert!(result.is_none(), "Login should fail with wrong password");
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
            "uncapped", "default", Some("all"), vec![], vec![],
            false, false, false, None, None, false, None,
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
