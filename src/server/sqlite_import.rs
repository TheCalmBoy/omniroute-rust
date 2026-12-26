//! Import a TypeScript OmniRoute `storage.sqlite` into this gateway.
//!
//! The TS gateway keeps provider connections (with credentials), provider
//! nodes, combos, gateway API keys and settings in SQLite. This importer
//! reads an uploaded copy of that file and maps what it finds onto the JSON
//! documents this fork persists, then writes through the same all-or-nothing
//! restore path as a JSON backup (`backup::restore`), so a failed apply
//! rolls every document back instead of leaving a mixture.
//!
//! Credentials are the point of the exercise and are never silently dropped:
//!
//! * `enc:v1:<iv_hex>:<ciphertext_hex>:<authTag_hex>` fields are decrypted
//!   with AES-256-GCM. The key is `scrypt(STORAGE_ENCRYPTION_KEY, salt)`
//!   with Node's default scrypt parameters (N=16384, r=8, p=1); both the
//!   current static salt (`omniroute-field-encryption-v1`) and the pre-v3.7.9
//!   legacy dynamic salt (`sha256(secret)[..16]`) are tried, because the
//!   GCM tag makes a wrong candidate fail closed rather than return garbage.
//! * Plaintext fields (passthrough mode, older installs) import as-is.
//! * If any credential field cannot be decrypted — no key supplied, wrong
//!   key, or an unrecognised legacy envelope — the import is *blocked* by
//!   default. The preview says so and counts the fields; applying requires
//!   the operator to explicitly pass `allow_without_credentials=1`.
//! * Gateway API keys import when the raw secret is present (plaintext or
//!   decryptable envelope). Rows that only carry a SHA-256 hash cannot be
//!   turned back into a usable key and are skipped with a report entry.
//!
//! The encryption key arrives per-request (header, or extracted from an
//! uploaded `server.env`/`.env`) and is never logged or stored. The uploaded
//! database streams to a temp file and is opened read-only; config tables
//! plus the usage tables are read (selected columns only — call-log bodies
//! never load). Usage rows land in `history.db`, deduped on a content
//! hash, so re-importing the same backup inserts nothing twice.
//!
//! The proxy registry imports too: `proxy_registry` rows become the stored
//! pool (`proxies.json`), with the password column decrypted like any other
//! credential (relay tokens hide in the notes JSON as `relayAuthEnc`).
//! `proxy_assignments` map by scope — provider → provider assignment,
//! account → that connection's `proxy_url` (tunnels) or an account pin by
//! proxy id (Cloudflare relays, which have no dial URL), global → the settings
//! `egress_proxy_url` fallback (a Cloudflare relay has no tunnel URL, so a
//! global relay becomes the upstream chain instead). Combo scope, pool
//! members past the first, and deno/vercel relays have no equivalent here
//! and are skipped with a report entry, never silently dropped.

use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use crate::server::backup::{self, Backup, BackupFile};
use crate::server::combos_admin::{validate_combo, ComboTarget, ManagedCombo};
use crate::server::providers_admin::{
    validate_base_url, validate_proxy_url_of, ConnectionExtras, ConnectionHeader,
    ProviderConnection, SsrfPolicy,
};
use crate::server::proxies_admin::{Proxy, ProxyKind, StoreFile as ProxyStoreFile, UpstreamChain};
use crate::server::security::ApiKeyEntry;
use crate::server::settings::Settings;

/// Upload cap: TS backups legitimately reach gigabytes and the upload
/// streams to a temp file; the streaming limit is free disk minus a
/// reserve, with this 16 GiB hard ceiling, enforced mid-stream.
pub const MAX_SQLITE_BYTES: usize = 16 * 1024 * 1024 * 1024;

/// Row cap per imported table. Connections/combos/keys are operator-scale;
/// a table past this is not a config database we should try to map.
const MAX_ROWS: usize = 200_000;

/// Cell cap for imported TEXT/BLOB values. Config and usage-metadata values
/// are small; a cell past this is corrupt or not a config database, and
/// copying it (or silently nulling it, dropping e.g. a credential) is worse
/// than refusing the import, matching the row-cap refusals below.
const MAX_CELL_BYTES: usize = 1_048_576;

/// Skipped-entry list cap in the report; the counts stay exact.
const MAX_SKIPS_LISTED: usize = 200;

const ENC_PREFIX: &str = "enc:v1:";
const STATIC_SALT: &[u8] = b"omniroute-field-encryption-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportMode {
    Merge,
    Replace,
}

impl ImportMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "merge" => Ok(Self::Merge),
            "replace" => Ok(Self::Replace),
            other => Err(format!(
                "unknown import mode \"{other}\" (expected merge or replace)"
            )),
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Replace => "replace",
        }
    }
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct TableCounts {
    pub provider_connections: usize,
    pub provider_nodes: usize,
    pub combos: usize,
    pub api_keys: usize,
    pub settings: usize,
    /// Usage rows (`usage_history`, or `call_logs` when that is all the
    /// database carries) mapped into `history.db`.
    pub usage_history: usize,
    /// Stored exits (`proxy_registry` → `proxies.json` pool).
    pub proxies: usize,
    /// Scope bindings (`proxy_assignments`). Existing/will-delete counts
    /// cover the provider tier stored in `proxies.json`; the global and
    /// account tiers live in settings/connection documents.
    pub proxy_assignments: usize,
    /// `key_value` modelAliases rows → `model-aliases.json`.
    pub model_aliases: usize,
    /// `key_value` customModels entries fanned out to connections.
    pub custom_models: usize,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct CredentialCounts {
    /// Fields carrying an `enc:v1:` envelope.
    pub encrypted_fields: usize,
    /// Envelope fields successfully decrypted with the supplied key.
    pub decrypted_fields: usize,
    /// Credential fields stored in plaintext (passthrough/older installs).
    pub plaintext_fields: usize,
    /// Credential fields present but not recoverable with what was supplied
    /// (no key, wrong key, malformed or legacy envelope).
    pub undecryptable_fields: usize,
    /// Subset of undecryptable: unrecognised legacy envelopes (e.g. XOR-era).
    pub legacy_fields: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Skipped {
    pub kind: String,
    pub name: String,
    pub reason: String,
    /// Rows collapsed into this entry (same kind + reason).
    pub count: usize,
}


/// One selectable slice of an import, mirroring selective export: the
/// preview lists every category the database carries with its count, and
/// apply imports only the selected ones. Absent selection = everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImportCategory {
    Accounts,
    Combos,
    ApiKeys,
    Usage,
    Proxies,
    Settings,
    Aliases,
    Models,
    Compression,
}

impl ImportCategory {
    pub const ALL: [Self; 9] = [
        Self::Accounts,
        Self::Combos,
        Self::ApiKeys,
        Self::Usage,
        Self::Proxies,
        Self::Settings,
        Self::Aliases,
        Self::Models,
        Self::Compression,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accounts => "accounts",
            Self::Combos => "combos",
            Self::ApiKeys => "api_keys",
            Self::Usage => "usage",
            Self::Proxies => "proxies",
            Self::Settings => "settings",
            Self::Aliases => "aliases",
            Self::Models => "models",
            Self::Compression => "compression",
        }
    }

    pub fn parse(raw: &str) -> Result<HashSet<Self>, String> {
        let mut selected = HashSet::new();
        for part in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let category = match part.to_ascii_lowercase().as_str() {
                "accounts" | "connections" | "provider_connections" => Self::Accounts,
                "combos" => Self::Combos,
                "api_keys" | "keys" => Self::ApiKeys,
                "usage" | "usage_history" | "history" => Self::Usage,
                "proxies" | "proxy" => Self::Proxies,
                "settings" => Self::Settings,
                "aliases" | "model_aliases" => Self::Aliases,
                "models" | "custom_models" => Self::Models,
                "compression" => Self::Compression,
                other => {
                    return Err(format!(
                        "unknown import category \"{other}\"; valid categories: {}",
                        Self::ALL
                            .iter()
                            .map(|c| c.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                }
            };
            selected.insert(category);
        }
        if selected.is_empty() {
            return Err(format!(
                "no import categories selected; valid categories: {}",
                Self::ALL
                    .iter()
                    .map(|c| c.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        Ok(selected)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CategoryInfo {
    pub name: String,
    /// Rows this category would import from the uploaded database.
    pub count: usize,
    pub selected: bool,
}

/// Drop every mapped row outside the selection, so preview counts,
/// credential blocking, replace semantics, and the apply all see only
/// what the operator picked. Returns the per-category availability list
/// (counts from before pruning) for the preview checkboxes.
fn prune_unselected(
    mapped: &mut Mapped,
    selection: Option<&HashSet<ImportCategory>>,
) -> Vec<CategoryInfo> {
    let counts = [
        (ImportCategory::Accounts, mapped.imported.provider_connections),
        (ImportCategory::Combos, mapped.imported.combos),
        (ImportCategory::ApiKeys, mapped.imported.api_keys),
        (ImportCategory::Usage, mapped.imported.usage_history),
        (
            ImportCategory::Proxies,
            mapped.imported.proxies + mapped.imported.proxy_assignments,
        ),
        (ImportCategory::Settings, mapped.imported.settings),
        (ImportCategory::Aliases, mapped.imported.model_aliases),
        (ImportCategory::Models, mapped.imported.custom_models),
        (ImportCategory::Compression, mapped.compression_patch.len()),
    ];
    let infos: Vec<CategoryInfo> = counts
        .iter()
        .map(|(category, count)| CategoryInfo {
            name: category.as_str().to_string(),
            count: *count,
            selected: selection.is_none_or(|s| s.contains(category)),
        })
        .collect();
    let Some(selection) = selection else {
        return infos;
    };
    let has = |c: ImportCategory| selection.contains(&c);
    if !has(ImportCategory::Accounts) {
        mapped.connections.clear();
        mapped.extras.clear();
        mapped.prefixes.clear();
        mapped.connection_proxy_disabled.clear();
        mapped.imported.provider_connections = 0;
        mapped.imported.provider_nodes = 0;
    }
    if !has(ImportCategory::Combos) {
        mapped.combos.clear();
        mapped.imported.combos = 0;
    }
    if !has(ImportCategory::ApiKeys) {
        mapped.api_keys.clear();
        mapped.imported.api_keys = 0;
    }
    if !has(ImportCategory::Usage) {
        mapped.usage.clear();
        mapped.usage_source = None;
        mapped.imported.usage_history = 0;
    }
    if !has(ImportCategory::Proxies) {
        mapped.proxies.clear();
        mapped.provider_proxies.clear();
        mapped.account_proxies.clear();
        mapped.account_proxy_pins.clear();
        mapped.legacy_proxies.clear();
        mapped.legacy_provider_proxies.clear();
        mapped.global_egress = None;
        mapped.proxy_enabled_global = true;
        mapped.imported.proxies = 0;
        mapped.imported.proxy_assignments = 0;
    }
    if !has(ImportCategory::Settings) {
        mapped.settings_patch.clear();
        mapped.system_prompt = None;
        mapped.imported.settings = 0;
    }
    if !has(ImportCategory::Aliases) {
        mapped.model_aliases.clear();
        mapped.imported.model_aliases = 0;
    }
    if !has(ImportCategory::Models) {
        mapped.model_fanouts.clear();
        mapped.capability_overrides.clear();
        mapped.imported.custom_models = 0;
    }
    if !has(ImportCategory::Compression) {
        mapped.compression_patch.clear();
        // The settings-document mirror of the compression head must not
        // leak in through the settings category.
        mapped.settings_patch.retain(|(key, _)| {
            !matches!(key.as_str(), "compressionEnabled" | "compressionDefaultMode")
        });
    }
    infos
}


/// Live import progress for the dashboard: one import runs at a time
/// (the apply guard), so a single process-wide slot is exact. The UI
/// polls `GET /v1/backup/import-progress` while its upload/apply
/// request is in flight and renders phase + rows done/total.
#[derive(Debug, Clone, Serialize)]
pub struct ImportProgress {
    pub active: bool,
    pub dry_run: bool,
    /// reading | mapping_usage | writing_config | writing_usage | done
    pub phase: String,
    pub done: usize,
    pub total: usize,
    pub started_at_ms: u128,
}

static IMPORT_PROGRESS: std::sync::Mutex<Option<ImportProgress>> =
    std::sync::Mutex::new(None);

pub fn import_progress() -> ImportProgress {
    IMPORT_PROGRESS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or(ImportProgress {
            active: false,
            dry_run: false,
            phase: "idle".to_string(),
            done: 0,
            total: 0,
            started_at_ms: 0,
        })
}

fn set_progress(dry_run: bool, phase: &str, done: usize, total: usize) {
    let mut slot = IMPORT_PROGRESS.lock().unwrap_or_else(|e| e.into_inner());
    let started_at_ms = match &*slot {
        Some(existing) if existing.active => existing.started_at_ms,
        _ => crate::server::security::now_ms(),
    };
    *slot = Some(ImportProgress {
        active: phase != "done",
        dry_run,
        phase: phase.to_string(),
        done,
        total,
        started_at_ms,
    });
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportReport {
    pub ok: bool,
    pub dry_run: bool,
    pub mode: String,
    pub restart_required: bool,
    /// Rows found in the uploaded database.
    pub counts: TableCounts,
    /// Rows mapped into this gateway's documents (preview: would import).
    pub imported: TableCounts,
    pub credentials: CredentialCounts,
    pub skipped: Vec<Skipped>,
    /// Exact skipped-row total (`skipped` itself is capped for display).
    pub skipped_total: usize,
    pub warnings: Vec<String>,
    /// Machine-readable blocked reason: `missing_key` | `wrong_key` |
    /// `undecryptable_legacy`. Null when not blocked.
    pub block_code: Option<String>,
    pub max_upload_bytes: usize,
    /// Rows currently in this gateway, per kind.
    pub existing_counts: TableCounts,
    /// Replace mode only: existing rows the apply would delete, per kind
    /// (only kinds this import actually replaces). Zero in merge mode.
    pub will_delete: TableCounts,
    /// Imported rows that would be new vs overwrite an existing row.
    pub imported_created: TableCounts,
    pub imported_updated: TableCounts,
    /// Credential tallies split by table kind, alongside the totals.
    pub credentials_by_kind: std::collections::BTreeMap<String, CredentialCounts>,
    /// Setting keys the settings patch will set.
    pub settings_keys: Vec<String>,
    /// True when credential fields exist that could not be decrypted.
    /// Applying is refused unless the operator explicitly proceeds without.
    pub blocked: bool,
    pub block_reason: Option<String>,
    /// Documents written (apply only; empty on dry-run).
    pub written: Vec<String>,
    /// Every selectable category with its would-import count and whether
    /// this preview/apply includes it (preview checkboxes).
    pub categories: Vec<CategoryInfo>,
    /// Category names this preview/apply includes.
    pub selected_categories: Vec<String>,
}

/// Failure carrying an HTTP status. `report` is set for the blocked-apply
/// refusal so the UI can render the same preview it would have shown.
#[derive(Debug)]
pub struct ImportError {
    pub status: u16,
    pub message: String,
    /// Machine-readable code (`corrupt_or_unsupported`, `too_large`, …).
    pub code: Option<String>,
    pub report: Option<ImportReport>,
}

impl ImportError {
    fn bad(message: impl Into<String>) -> Self {
        Self {
            status: 400,
            message: message.into(),
            code: Some("corrupt_or_unsupported".to_string()),
            report: None,
        }
    }
}

/// Extract `STORAGE_ENCRYPTION_KEY` candidates from an uploaded
/// `server.env`/`.env` text. Returns the value the current TS parser reads,
/// plus — when it differs — the value the pre-first-`=`-fix parser read
/// (it cut the value at a second `=`), because data encrypted under either
/// reading must stay recoverable. Never logged by callers.
pub fn secrets_from_env_text(text: &str) -> Vec<String> {
    let mut current: Option<String> = None;
    let mut before_fix: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        let trimmed = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let Some(eq) = trimmed.find('=') else {
            continue;
        };
        if trimmed[..eq].trim() != "STORAGE_ENCRYPTION_KEY" {
            continue;
        }
        if before_fix.is_none() {
            // Old reader: split("=", 2) in JS keeps only the piece before a
            // second "=", then strips one pair of surrounding quotes.
            let old = trimmed.split('=').nth(1).unwrap_or("").trim();
            let old = old
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| old.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .unwrap_or(old);
            if !old.is_empty() {
                before_fix = Some(old.to_string());
            }
        }
        if current.is_none() {
            let value = parse_env_value(&trimmed[eq + 1..]);
            if !value.is_empty() {
                current = Some(value);
            }
        }
    }
    let mut out: Vec<String> = Vec::new();
    for candidate in [current, before_fix].into_iter().flatten() {
        if candidate.trim().is_empty() {
            continue;
        }
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

/// TS `.env` value parsing: quoted values are verbatim; an unquoted `#`
/// preceded by whitespace starts a comment.
fn parse_env_value(raw: &str) -> String {
    let value = raw.trim();
    if value.len() >= 2 {
        let quote = value.as_bytes()[0];
        if quote == b'"' || quote == b'\'' {
            if let Some(end) = value[1..].find(quote as char) {
                return value[1..1 + end].to_string();
            }
        }
    }
    match value.find(" #").or_else(|| value.find("\t#")) {
        Some(idx) => value[..idx].trim().to_string(),
        None => value.to_string(),
    }
}

/// Derived-key candidates + running credential tallies. Derivation is
/// lazy: the static-salt keys are derived on the first envelope, the
/// legacy dynamic-salt keys only if a static key fails — a plaintext-only
/// database never pays for scrypt at all.
struct Decryptor {
    secrets: Vec<String>,
    static_keys: Option<Vec<[u8; 32]>>,
    dynamic_keys: Option<Vec<[u8; 32]>>,
    counts: CredentialCounts,
    by_kind: std::collections::BTreeMap<String, CredentialCounts>,
    current_kind: &'static str,
}

impl Decryptor {
    fn new(secrets: &[String]) -> Self {
        Self {
            secrets: secrets
                .iter()
                .filter(|s| !s.trim().is_empty())
                .cloned()
                .collect(),
            static_keys: None,
            dynamic_keys: None,
            counts: CredentialCounts::default(),
            by_kind: std::collections::BTreeMap::new(),
            current_kind: "provider_connections",
        }
    }

    fn has_key(&self) -> bool {
        !self.secrets.is_empty()
    }

    fn keys(&mut self, dynamic: bool) -> &[[u8; 32]] {
        let slot = if dynamic {
            &mut self.dynamic_keys
        } else {
            &mut self.static_keys
        };
        if slot.is_none() {
            let mut keys: Vec<[u8; 32]> = Vec::new();
            for secret in &self.secrets {
                let salt: Vec<u8> = if dynamic {
                    use sha2::{Digest, Sha256};
                    Sha256::digest(secret.as_bytes())[..16].to_vec()
                } else {
                    STATIC_SALT.to_vec()
                };
                if let Some(key) = derive_key(secret, &salt) {
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                }
            }
            *slot = Some(keys);
        }
        slot.as_deref().unwrap_or(&[])
    }

    fn bump(&mut self, f: impl Fn(&mut CredentialCounts)) {
        f(&mut self.counts);
        f(self
            .by_kind
            .entry(self.current_kind.to_string())
            .or_default());
    }

    /// Resolve one credential field to plaintext, tallying what it was.
    /// `None` in (or empty) is `None` out with no tally; an undecryptable
    /// envelope is `None` out with the undecryptable tally bumped, which is
    /// what blocks the import by default.
    fn credential(&mut self, raw: Option<&str>) -> Option<String> {
        let raw = raw.map(str::trim).filter(|s| !s.is_empty())?;
        if let Some(body) = raw.strip_prefix(ENC_PREFIX) {
            self.bump(|c| c.encrypted_fields += 1);
            match self.decrypt_envelope(body) {
                Some(plain) => {
                    self.bump(|c| c.decrypted_fields += 1);
                    Some(plain)
                }
                None => {
                    self.bump(|c| c.undecryptable_fields += 1);
                    None
                }
            }
        } else if is_legacy_envelope(raw) {
            self.bump(|c| {
                c.legacy_fields += 1;
                c.undecryptable_fields += 1;
            });
            None
        } else {
            self.bump(|c| c.plaintext_fields += 1);
            Some(raw.to_string())
        }
    }

    fn decrypt_envelope(&mut self, body: &str) -> Option<String> {
        use aes_gcm::aead::{Aead, KeyInit};
        use aes_gcm::AesGcm;
        type Aes256Gcm16 = AesGcm<aes_gcm::aes::Aes256, aes_gcm::aead::consts::U16>;
        let mut parts = body.split(':');
        let iv = hex_decode(parts.next()?)?;
        let ciphertext = hex_decode(parts.next()?)?;
        let tag = hex_decode(parts.next()?)?;
        if parts.next().is_some() || iv.len() != 16 || tag.len() != 16 {
            return None;
        }
        let mut sealed = ciphertext;
        sealed.extend_from_slice(&tag);
        for dynamic in [false, true] {
            // Copy the (tiny) key list so the borrow ends before the
            // next lazy derivation.
            let keys: Vec<[u8; 32]> = self.keys(dynamic).to_vec();
            for key in &keys {
                let cipher = Aes256Gcm16::new_from_slice(key).ok()?;
                let nonce = aes_gcm::Nonce::from_slice(&iv);
                if let Ok(plain) = cipher.decrypt(nonce, sealed.as_slice()) {
                    if let Ok(text) = String::from_utf8(plain) {
                        return Some(text);
                    }
                }
            }
            if self.secrets.is_empty() {
                break;
            }
        }
        None
    }

    /// Walk a JSON value (providerSpecificData, custom headers) decrypting
    /// every envelope string in place. Undecryptable envelopes become null
    /// so ciphertext is never forwarded upstream as if it were a key.
    fn decrypt_json(&mut self, value: &mut Value) {
        match value {
            Value::String(s) => {
                if s.starts_with(ENC_PREFIX) || is_legacy_envelope(s) {
                    let resolved = self.credential(Some(s));
                    *value = match resolved {
                        Some(plain) => Value::String(plain),
                        None => Value::Null,
                    };
                }
            }
            Value::Array(rows) => {
                for row in rows {
                    self.decrypt_json(row);
                }
            }
            Value::Object(map) => {
                for slot in map.values_mut() {
                    self.decrypt_json(slot);
                }
            }
            _ => {}
        }
    }
}

/// Envelopes from schemes this importer cannot read (pre-AES XOR-era and
/// friends). Recognised so they block + report instead of importing as a
/// literal "key" that would fail upstream.
fn is_legacy_envelope(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    // Any enc: envelope that is not exactly enc:v1: is unreadable here;
    // importing it as a literal key would silently break the credential.
    (lower.starts_with("enc:") && !raw.starts_with(ENC_PREFIX))
        || lower.starts_with("xor:")
        || lower.starts_with("legacy:")
}

fn derive_key(secret: &str, salt: &[u8]) -> Option<[u8; 32]> {
    // Node scryptSync defaults: N=16384 (log_n=14), r=8, p=1.
    let params = scrypt::Params::new(14, 8, 1, 32).ok()?;
    let mut key = [0u8; 32];
    scrypt::scrypt(secret.as_bytes(), salt, &params, &mut key).ok()?;
    Some(key)
}

fn hex_decode(raw: &str) -> Option<Vec<u8>> {
    if raw.len() % 2 != 0 {
        return None;
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(raw.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let hi = (bytes[i] as char).to_digit(16)?;
        let lo = (bytes[i + 1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
        i += 2;
    }
    Some(out)
}

// ── row access ──────────────────────────────────────────────────────────────

type Row = Map<String, Value>;

fn open_database(bytes: &[u8]) -> Result<rusqlite::Connection, ImportError> {
    if bytes.len() < 100 || &bytes[..16] != b"SQLite format 3\0" {
        return Err(ImportError::bad(
            "upload is not a SQLite database (expected the TypeScript gateway's storage.sqlite)",
        ));
    }
    let mut conn = rusqlite::Connection::open_in_memory()
        .map_err(|e| ImportError::bad(format!("could not open sqlite upload: {e}")))?;
    conn.deserialize_read_exact(
        rusqlite::MAIN_DB,
        std::io::Cursor::new(bytes),
        bytes.len(),
        true,
    )
    .map_err(|e| ImportError::bad(format!("could not read sqlite upload: {e}")))?;
    // Belt and braces on top of the read-only deserialize: this connection
    // must never write, and a hostile schema must not run triggers/views
    // we did not ask for. We only ever SELECT from named tables.
    let _ = conn.execute_batch("PRAGMA query_only = ON;");
    Ok(conn)
}

/// Open an uploaded database from its streamed temp file, read-only.
/// Only the named config tables are ever SELECTed, so a multi-gigabyte
/// call-log table costs disk, not memory or time.
fn open_database_path(path: &Path) -> Result<(rusqlite::Connection, bool), ImportError> {
    use std::io::Read;
    let meta = std::fs::metadata(path)
        .map_err(|e| ImportError::bad(format!("could not stat sqlite upload: {e}")))?;
    let _ = meta;
    let mut header = [0u8; 100];
    let read = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut header))
        .map_err(|e| ImportError::bad(format!("could not read sqlite upload: {e}")))?;
    if read < 100 || &header[..16] != b"SQLite format 3\0" {
        return Err(ImportError::bad(
            "upload is not a SQLite database (expected the TypeScript gateway's storage.sqlite)",
        ));
    }
    let wal = header[18] == 2 || header[19] == 2;
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| ImportError::bad(format!("could not open sqlite upload: {e}")))?;
    let _ = conn
        .execute_batch("PRAGMA query_only = ON; PRAGMA cache_size = -4096; PRAGMA mmap_size = 0;");
    Ok((conn, wal))
}

fn table_exists(conn: &rusqlite::Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |_| Ok(()),
    )
    .is_ok()
}

/// One SQLite cell as JSON. Oversize TEXT/BLOB cells refuse the whole
/// import (fail closed, like the row caps): materialising them risks OOM
/// on a hostile file, and nulling them would silently drop whatever the
/// cell carried. The error names table/column/size only, never content —
/// the column may hold a credential.
#[allow(clippy::result_large_err)]
fn cell_value(
    table: &str,
    column: &str,
    cell: Result<rusqlite::types::ValueRef<'_>, rusqlite::Error>,
) -> Result<Value, ImportError> {
    let oversize = |len: usize| {
        ImportError::bad(format!(
            "table {table} column {} has a {len}-byte cell (cap {MAX_CELL_BYTES}); \
             refusing to import a database with oversize cells",
            crate::sanitize_log_field(column)
        ))
    };
    match cell {
        Ok(rusqlite::types::ValueRef::Null) => Ok(Value::Null),
        Ok(rusqlite::types::ValueRef::Integer(n)) => Ok(json!(n)),
        Ok(rusqlite::types::ValueRef::Real(f)) => {
            Ok(serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number))
        }
        Ok(rusqlite::types::ValueRef::Text(t)) => {
            if t.len() > MAX_CELL_BYTES {
                Err(oversize(t.len()))
            } else {
                Ok(Value::String(String::from_utf8_lossy(t).into_owned()))
            }
        }
        Ok(rusqlite::types::ValueRef::Blob(b)) => {
            if b.len() > MAX_CELL_BYTES {
                Err(oversize(b.len()))
            } else {
                Ok(Value::String(String::from_utf8_lossy(b).into_owned()))
            }
        }
        Err(e) => Err(ImportError::bad(format!(
            "could not read table {table}: {e}"
        ))),
    }
}

/// All rows of `table` as JSON objects keyed by column name, or `None` when
/// the table is absent (older/newer TS schema). Column sets vary across TS
/// versions, so mapping below reads by alias lists rather than fixed DDL.
fn table_rows(conn: &rusqlite::Connection, table: &str) -> Result<Option<Vec<Row>>, ImportError> {
    if !table_exists(conn, table) {
        return Ok(None);
    }
    let mut stmt = conn
        .prepare(&format!("SELECT * FROM \"{table}\" LIMIT {}", MAX_ROWS + 1))
        .map_err(|e| ImportError::bad(format!("could not read table {table}: {e}")))?;
    let columns: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    let mut rows = Vec::new();
    let mut query = stmt
        .query([])
        .map_err(|e| ImportError::bad(format!("could not read table {table}: {e}")))?;
    while let Some(row) = query
        .next()
        .map_err(|e| ImportError::bad(format!("could not read table {table}: {e}")))?
    {
        if rows.len() >= MAX_ROWS {
            return Err(ImportError::bad(format!(
                "table {table} has more than {MAX_ROWS} rows; refusing to import a database this large"
            )));
        }
        let mut map = Map::new();
        for (idx, column) in columns.iter().enumerate() {
            let value = cell_value(table, column, row.get_ref(idx))?;
            map.insert(column.clone(), value);
        }
        rows.push(map);
    }
    Ok(Some(rows))
}

fn row_str<'a>(row: &'a Row, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| row.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn row_i64(row: &Row, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|k| match row.get(*k) {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    })
}

fn row_bool(row: &Row, keys: &[&str]) -> Option<bool> {
    keys.iter().find_map(|k| match row.get(*k) {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::Number(n)) => n.as_i64().map(|n| n != 0),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    })
}

fn json_str<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| value.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Parse a stored JSON text column; `None` for absent/blank/broken.
fn parse_json_text(raw: Option<&str>) -> Option<Value> {
    let raw = raw.map(str::trim).filter(|s| !s.is_empty())?;
    serde_json::from_str(raw).ok()
}

/// ISO-8601 / epoch timestamps TS writes, as epoch milliseconds.
fn timestamp_ms(raw: Option<&str>) -> Option<u128> {
    let raw = raw.map(str::trim).filter(|s| !s.is_empty())?;
    if let Ok(n) = raw.parse::<i64>() {
        // Seconds vs milliseconds by magnitude.
        return Some(if n > 10_000_000_000 {
            n as u128
        } else if n > 0 {
            (n as u128) * 1000
        } else {
            return None;
        });
    }
    parse_iso_ms(raw)
}

fn parse_iso_ms(raw: &str) -> Option<u128> {
    // YYYY-MM-DD[T ]HH:MM:SS(.fff)?(Z|±HH:MM)?
    let bytes = raw.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let num =
        |from: usize, len: usize| -> Option<i64> { raw.get(from..from + len)?.parse::<i64>().ok() };
    let (year, month, day) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (hour, minute, second) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut millis: i64 = 0;
    let mut rest = &raw[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        let digits: String = frac.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            let padded = format!("{digits:0<3}");
            millis = padded[..3].parse::<i64>().ok()?;
            rest = &frac[digits.len()..];
        }
    }
    let offset_secs: i64 = if rest.is_empty() || rest.eq_ignore_ascii_case("z") {
        0
    } else {
        let sign = match rest.as_bytes()[0] {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        let body = &rest[1..];
        let (oh, om) = match body.split_once(':') {
            Some((h, m)) => (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?),
            None if body.len() == 4 => (
                body[..2].parse::<i64>().ok()?,
                body[2..].parse::<i64>().ok()?,
            ),
            None => (body.parse::<i64>().ok()?, 0),
        };
        sign * (oh * 3600 + om * 60)
    };
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs;
    if secs < 0 {
        return None;
    }
    Some((secs as u128) * 1000 + millis as u128)
}

/// Howard Hinnant's `days_from_civil` (inverse of backup's civil_from_days).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    // Caller (parse_iso_ms) validates month in 1..=12, day in 1..=31.
    crate::time::days_from_civil(year, month as u32, day as u32)
}

// ── mapping ─────────────────────────────────────────────────────────────────

struct NodeInfo {
    /// Provider id connections/combos should use in this gateway.
    provider_id: String,
    custom_kind: Option<String>,
    base_url: Option<String>,
    api_type: Option<String>,
    chat_path: Option<String>,
    prefix: Option<String>,
    headers: Vec<ConnectionHeader>,
}

/// Where a TS global-scope assignment lands in this gateway.
enum GlobalEgress {
    /// Tunnel proxy: the settings fallback URL (credentials spliced in).
    Url(String),
    /// Cloudflare relay: no tunnel URL exists, so the upstream chain.
    Chain(String),
}

/// Model-list data from a `key_value` namespace that lands on connections:
/// custom models and compat overrides are provider-scoped (fan out to every
/// connection of the provider), synced models are connection-scoped.
struct ModelFanout {
    provider: String,
    connection_id: Option<String>,
    models: Vec<String>,
    hidden: Vec<String>,
    metadata: HashMap<String, crate::registry::ModelMetadata>,
    synced: bool,
}

struct Mapped {
    connections: Vec<ProviderConnection>,
    extras: HashMap<String, ConnectionExtras>,
    prefixes: BTreeMap<String, String>,
    combos: Vec<ManagedCombo>,
    api_keys: Vec<ApiKeyEntry>,
    settings_patch: Vec<(String, Value)>,
    system_prompt: Option<String>,
    proxies: Vec<Proxy>,
    /// provider id → proxy id (provider-scope assignments).
    provider_proxies: BTreeMap<String, String>,
    global_egress: Option<GlobalEgress>,
    /// (connection id, dial URL) from account-scope tunnel assignments.
    account_proxies: Vec<(String, String)>,
    /// (connection id, proxy id) from account-scope relay assignments: a
    /// relay has no dial URL to copy, so it pins by stored-record id.
    account_proxy_pins: Vec<(String, String)>,
    /// TS `proxyEnabled` setting; false means assignments stay inert.
    proxy_enabled_global: bool,
    /// Connections whose TS `proxy_enabled` toggle is off.
    connection_proxy_disabled: HashSet<String>,
    model_aliases: BTreeMap<String, String>,
    managed_alias_names: HashSet<String>,
    model_fanouts: Vec<ModelFanout>,
    capability_overrides: Vec<crate::server::capability_overrides::CapabilityOverride>,
    /// Normalized snake_case compression keys for `omniroute.toml`.
    compression_patch: Vec<(String, Value)>,
    /// Legacy `proxyConfig` records/assignments, applied only where the
    /// proxy registry did not already assign that scope.
    legacy_proxies: Vec<Proxy>,
    legacy_provider_proxies: BTreeMap<String, String>,
    usage: Vec<crate::history::HistoryRecord>,
    usage_source: Option<&'static str>,
    counts: TableCounts,
    imported: TableCounts,
    skipped: Vec<Skipped>,
    skipped_total: usize,
    warnings: Vec<String>,
}

impl Mapped {
    fn skip(&mut self, kind: &str, name: &str, reason: impl Into<String>) {
        self.skipped_total += 1;
        let reason = reason.into();
        if let Some(existing) = self
            .skipped
            .iter_mut()
            .find(|entry| entry.kind == kind && entry.reason == reason)
        {
            existing.count += 1;
            return;
        }
        if self.skipped.len() < MAX_SKIPS_LISTED {
            self.skipped.push(Skipped {
                kind: kind.to_string(),
                name: name.to_string(),
                reason,
                count: 1,
            });
        }
    }
}

fn slug_ok(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 80
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn slugify(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_matches('-').chars().take(60).collect()
}

/// Headers from a TS custom-headers value: array of {name,value} /
/// {key,value}, or an object map. Values may be envelopes.
fn parse_headers(decryptor: &mut Decryptor, raw: Option<&Value>) -> Vec<ConnectionHeader> {
    let mut value = match raw {
        Some(Value::String(s)) => match parse_json_text(Some(s)) {
            Some(v) => v,
            None => return Vec::new(),
        },
        Some(v) => v.clone(),
        None => return Vec::new(),
    };
    decryptor.decrypt_json(&mut value);
    let mut headers = Vec::new();
    match &value {
        Value::Array(rows) => {
            for row in rows {
                if let (Some(name), Some(val)) = (
                    json_str(row, &["name", "key", "header"]),
                    row.get("value").and_then(Value::as_str),
                ) {
                    headers.push(ConnectionHeader {
                        name: name.to_string(),
                        value: val.to_string(),
                    });
                }
            }
        }
        Value::Object(map) => {
            for (name, val) in map {
                if let Some(val) = val.as_str() {
                    headers.push(ConnectionHeader {
                        name: name.clone(),
                        value: val.to_string(),
                    });
                }
            }
        }
        _ => {}
    }
    crate::server::providers_admin::sanitize_headers(&headers).unwrap_or_default()
}

fn map_nodes(
    decryptor: &mut Decryptor,
    rows: &[Row],
    mapped: &mut Mapped,
) -> HashMap<String, NodeInfo> {
    let mut nodes: HashMap<String, NodeInfo> = HashMap::new();
    for row in rows {
        let Some(id) = row_str(row, &["id"]) else {
            mapped.skip("provider_node", "(no id)", "node row has no id");
            continue;
        };
        let node_type = row_str(row, &["type", "api_type", "apiType"])
            .unwrap_or("")
            .to_ascii_lowercase();
        let custom_kind = match node_type.as_str() {
            "openai" | "openai-compatible" | "chat" | "responses" | "openai-responses" => {
                Some("openai".to_string())
            }
            "anthropic" | "anthropic-compatible" => Some("anthropic".to_string()),
            "cc" | "claude-code" => Some("cc".to_string()),
            _ => None,
        };
        let base_url = row_str(row, &["base_url", "baseUrl", "url"]).map(str::to_string);
        // A node with an endpoint is a custom provider: keep its id when it
        // is slug-shaped (stripping the legacy family prefix, which the
        // custom_kind now declares), otherwise slugify the name/id.
        let short = crate::registry::short_provider_slug(id);
        let provider_id = if slug_ok(short) {
            short.to_string()
        } else {
            let from_name = row_str(row, &["name"]).map(slugify).unwrap_or_default();
            if from_name.is_empty() {
                slugify(id)
            } else {
                from_name
            }
        };
        if provider_id.is_empty() {
            mapped.skip("provider_node", id, "could not derive a provider id");
            continue;
        }
        let headers = parse_headers(
            decryptor,
            row.get("custom_headers")
                .or_else(|| row.get("customHeaders"))
                .or_else(|| row.get("headers")),
        );
        nodes.insert(
            id.to_string(),
            NodeInfo {
                provider_id,
                custom_kind: if base_url.is_some() {
                    custom_kind
                } else {
                    None
                },
                base_url,
                api_type: row_str(row, &["api_type", "apiType"]).map(str::to_string),
                chat_path: row_str(row, &["chat_path", "chatPath"]).map(str::to_string),
                prefix: row_str(row, &["prefix"]).map(str::to_string),
                headers,
            },
        );
        mapped.imported.provider_nodes += 1;
    }
    nodes
}

fn map_connections(
    decryptor: &mut Decryptor,
    rows: &[Row],
    nodes: &HashMap<String, NodeInfo>,
    mapped: &mut Mapped,
) {
    // TS order is priority-then-age; preserve it so equal-priority pools
    // fail over in the order the operator arranged.
    let mut ordered: Vec<&Row> = rows.iter().collect();
    ordered.sort_by(|a, b| {
        let pa = row_i64(a, &["priority", "global_priority"]).unwrap_or(0);
        let pb = row_i64(b, &["priority", "global_priority"]).unwrap_or(0);
        pa.cmp(&pb).then_with(|| {
            row_str(a, &["created_at"])
                .unwrap_or("")
                .cmp(row_str(b, &["created_at"]).unwrap_or(""))
        })
    });

    for row in ordered {
        let provider_raw = row_str(row, &["provider", "provider_id", "provider_node_id"]);
        let Some(provider_raw) = provider_raw else {
            mapped.skip(
                "provider_connection",
                "(no provider)",
                "row has no provider",
            );
            continue;
        };
        let id = row_str(row, &["id"])
            .map(str::to_string)
            .unwrap_or_else(|| format!("ts-{}", crate::server::security::random_id(12)));
        let node = nodes.get(provider_raw);
        let provider = node
            .map(|n| n.provider_id.clone())
            .unwrap_or_else(|| provider_raw.to_string());

        // providerSpecificData: decrypt every envelope inside, then lift
        // the fields this gateway models natively; the rest rides along as
        // oauth.provider_specific_data exactly as a hand-written row would.
        let mut psd = parse_json_text(row_str(
            row,
            &["provider_specific_data", "providerSpecificData"],
        ))
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}));
        decryptor.decrypt_json(&mut psd);
        let psd_get = |keys: &[&str]| json_str(&psd, keys).map(str::to_string);

        let api_key = decryptor.credential(row_str(row, &["api_key", "apiKey"]));
        let access_token = decryptor.credential(row_str(row, &["access_token", "accessToken"]));
        let refresh_token = decryptor.credential(row_str(row, &["refresh_token", "refreshToken"]));
        let id_token = decryptor.credential(row_str(row, &["id_token", "idToken"]));

        let mut base_url = row_str(row, &["base_url", "baseUrl"])
            .map(str::to_string)
            .or_else(|| psd_get(&["baseUrl", "base_url"]))
            .or_else(|| node.and_then(|n| n.base_url.clone()));
        // Imported data never self-authorizes internal egress: an
        // internal base imports disabled without the opt-in, for the
        // operator to review and enable in the dashboard.
        let mut imported_internal = false;
        if let Some(url) = base_url.take() {
            match validate_base_url(&url, SsrfPolicy::AllowInternal) {
                Ok(valid) => {
                    imported_internal =
                        crate::server::providers_admin::url_host_is_internal(&valid);
                    if imported_internal {
                        mapped.warnings.push(format!(
                            "connection {id}: imported internal base_url; connection imported disabled without allow-internal — review and enable it in the dashboard"
                        ));
                    }
                    base_url = Some(valid);
                }
                Err(e) => mapped.warnings.push(format!(
                    "connection {id}: dropped invalid base_url ({e}); credential kept"
                )),
            }
        }
        // TS per-connection proxy toggle: off means direct egress for this
        // connection, whatever proxy fields the row still carries.
        let proxy_disabled = row_bool(row, &["proxy_enabled", "proxyEnabled"]) == Some(false);
        if proxy_disabled {
            mapped.connection_proxy_disabled.insert(id.clone());
        }
        let proxy_raw = if proxy_disabled {
            None
        } else {
            row_str(row, &["proxy_url", "proxyUrl"])
                .map(str::to_string)
                .or_else(|| psd_get(&["proxyUrl", "proxy_url"]))
        };
        let proxy_url = match proxy_raw {
            Some(raw) => {
                let resolved = decryptor.credential(Some(&raw));
                match resolved {
                    Some(url) => validate_proxy_url_of(Some(&url)).ok().flatten(),
                    None => None,
                }
            }
            None => None,
        };

        let mut model_list: Vec<String> = Vec::new();
        for key in ["models", "model_list", "modelList"] {
            if let Some(list) = psd.get(key).and_then(Value::as_array) {
                for entry in list {
                    if let Some(model) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        model_list.push(model.to_string());
                    } else if let Some(model) = json_str(entry, &["id", "name", "model"]) {
                        model_list.push(model.to_string());
                    }
                }
            }
        }
        if model_list.is_empty() {
            if let Some(models) = parse_json_text(row_str(row, &["models"])) {
                if let Some(list) = models.as_array() {
                    for entry in list {
                        if let Some(model) = entry.as_str() {
                            model_list.push(model.to_string());
                        }
                    }
                }
            }
        }
        if model_list.is_empty() {
            if let Some(default_model) = row_str(row, &["default_model", "defaultModel"]) {
                model_list.push(default_model.to_string());
            }
        }

        let expires_at = timestamp_ms(row_str(
            row,
            &["token_expires_at", "expires_at", "expiresAt"],
        ))
        .map(|ms| ms as u64);
        let name = row_str(row, &["name", "display_name", "displayName", "email"])
            .unwrap_or(provider_raw)
            .to_string();
        let priority = row_i64(row, &["priority", "global_priority"])
            .filter(|p| *p > 0)
            .map(|p| p as u32);

        let mut oauth = Map::new();
        if let Some(v) = access_token {
            oauth.insert("access_token".into(), json!(v));
        }
        if let Some(v) = refresh_token {
            oauth.insert("refresh_token".into(), json!(v));
        }
        if let Some(v) = id_token {
            oauth.insert("id_token".into(), json!(v));
        }
        if let Some(v) = expires_at {
            oauth.insert("expires_at".into(), json!(v));
        }
        if let Some(project) = row_str(row, &["project_id", "projectId"]) {
            oauth.insert("project_id".into(), json!(project));
        }
        if psd.as_object().is_some_and(|o| !o.is_empty()) {
            oauth.insert("provider_specific_data".into(), psd.clone());
        }

        let mut conn = Map::new();
        conn.insert("id".into(), json!(id));
        conn.insert("provider".into(), json!(provider));
        if let Some(kind) = node.and_then(|n| n.custom_kind.clone()) {
            conn.insert("custom_kind".into(), json!(kind));
        }
        conn.insert("name".into(), json!(name));
        if let Some(v) = api_key {
            conn.insert("api_key".into(), json!(v));
        }
        if let Some(v) = base_url {
            conn.insert("base_url".into(), json!(v));
        }
        conn.insert("allow_internal".into(), json!(false));
        let api_type = row_str(row, &["api_type", "apiType"])
            .map(str::to_string)
            .or_else(|| psd_get(&["apiType", "api_type"]))
            .or_else(|| node.and_then(|n| n.api_type.clone()));
        if let Some(v) = api_type {
            conn.insert("api_type".into(), json!(v));
        }
        let chat_path =
            psd_get(&["chatPath", "chat_path"]).or_else(|| node.and_then(|n| n.chat_path.clone()));
        if let Some(v) = chat_path {
            conn.insert("chat_path".into(), json!(v));
        }
        if let Some(v) = psd_get(&["accountId", "account_id"]) {
            conn.insert("account_id".into(), json!(v));
        }
        if let Some(v) = proxy_url {
            conn.insert("proxy_url".into(), json!(v));
        }
        if !model_list.is_empty() {
            conn.insert("model_list".into(), json!(model_list));
        }
        conn.insert(
            "enabled".into(),
            json!(
                row_bool(row, &["is_active", "isActive", "enabled"]).unwrap_or(true)
                    && !imported_internal
            ),
        );
        if let Some(p) = priority {
            conn.insert("priority".into(), json!(p));
        }
        if let Some(created) = timestamp_ms(row_str(row, &["created_at", "createdAt"])) {
            conn.insert("created_at_ms".into(), json!(created));
        }
        conn.insert("oauth".into(), Value::Object(oauth));

        match serde_json::from_value::<ProviderConnection>(Value::Object(conn)) {
            Ok(connection) => {
                // Headers: node-level first, connection-level overrides.
                let mut headers = node.map(|n| n.headers.clone()).unwrap_or_default();
                let own = parse_headers(
                    decryptor,
                    psd.get("customHeaders")
                        .or_else(|| psd.get("custom_headers"))
                        .or_else(|| psd.get("headers")),
                );
                for header in own {
                    headers.retain(|h| !h.name.eq_ignore_ascii_case(&header.name));
                    headers.push(header);
                }
                if !headers.is_empty() {
                    mapped.extras.insert(
                        connection.id.clone(),
                        ConnectionExtras {
                            headers,
                            timeout_ms: None,
                        probe_model: None,
                        },
                    );
                }
                mapped.connections.push(connection);
                mapped.imported.provider_connections += 1;
            }
            Err(e) => mapped.skip("provider_connection", &id, format!("mapping failed: {e}")),
        }
    }

    // Provider prefixes from nodes (model prefix -> provider id).
    for node in nodes.values() {
        if let Some(prefix) = &node.prefix {
            let prefix = prefix.trim().trim_end_matches('/');
            if prefix.is_empty() || prefix == node.provider_id {
                continue;
            }
            let shape = crate::server::provider_prefixes::validate_prefix_shape(prefix);
            if shape.is_ok()
                && !crate::server::provider_prefixes::is_reserved(prefix)
                && !mapped.prefixes.values().any(|p| p == prefix)
            {
                mapped
                    .prefixes
                    .insert(node.provider_id.clone(), prefix.to_string());
            } else {
                let why = if let Err(e) = shape {
                    e
                } else if crate::server::provider_prefixes::is_reserved(prefix) {
                    "reserved prefix".to_string()
                } else {
                    "claimed by another imported provider".to_string()
                };
                mapped.warnings.push(format!(
                    "provider {}: prefix \"{prefix}\" not imported ({why})",
                    node.provider_id
                ));
            }
        }
    }
}

/// Rewrite a combo step's provider segment through the node/prefix map.
fn remap_target(target: &str, remap: &HashMap<String, String>) -> String {
    let trimmed = target.trim();
    match trimmed.split_once('/') {
        Some((head, rest)) => match remap.get(head) {
            Some(provider) if provider != head => format!("{provider}/{rest}"),
            _ => trimmed.to_string(),
        },
        None => remap
            .get(trimmed)
            .cloned()
            .unwrap_or_else(|| trimmed.to_string()),
    }
}

fn map_combo_step(entry: &Value, remap: &HashMap<String, String>) -> Option<ComboTarget> {
    if let Some(spec) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(ComboTarget {
            target: remap_target(spec, remap),
            ..ComboTarget::default()
        });
    }
    if !entry.is_object() {
        return None;
    }
    let target = if let Some(spec) = json_str(entry, &["target", "spec", "id"]) {
        spec.to_string()
    } else {
        let provider = json_str(entry, &["provider", "providerId", "provider_id"]);
        let model = json_str(entry, &["model", "modelId", "model_id", "name"]);
        match (provider, model) {
            (Some(p), Some(m)) if m.starts_with(&format!("{p}/")) => m.to_string(),
            (Some(p), Some(m)) => format!("{p}/{m}"),
            (Some(p), None) => p.to_string(),
            (None, Some(m)) => m.to_string(),
            (None, None) => return None,
        }
    };
    let weight = entry
        .get("weight")
        .and_then(Value::as_f64)
        .filter(|w| w.is_finite() && (0.0..=100.0).contains(w))
        .unwrap_or(0.0);
    let connection_id = json_str(
        entry,
        &["connectionId", "connection_id", "accountId", "account_id"],
    )
    .map(str::to_string);
    let allowed: Vec<String> = ["allowedConnectionIds", "allowed_connection_ids"]
        .iter()
        .find_map(|k| entry.get(*k).and_then(Value::as_array))
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Some(ComboTarget {
        target: remap_target(&target, remap),
        weight,
        label: json_str(entry, &["label"]).map(str::to_string),
        hidden: entry
            .get("hidden")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        fallback_only_on_quota_exhaustion: entry
            .get("fallbackOnlyOnQuotaExhaustion")
            .or_else(|| entry.get("fallback_only_on_quota_exhaustion"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        schedule: None,
        enabled: entry
            .get("enabled")
            .or_else(|| entry.get("isActive"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        // Pin and subset are mutually exclusive here; the pin wins.
        connection_id: connection_id.clone(),
        allowed_connection_ids: if connection_id.is_some() {
            Vec::new()
        } else {
            allowed
        },
    })
}

fn map_combos(rows: &[Row], remap: &HashMap<String, String>, mapped: &mut Mapped) {
    for row in rows {
        let data = parse_json_text(row_str(row, &["data", "config", "definition"]))
            .unwrap_or_else(|| json!({}));
        let name = row_str(row, &["name"])
            .or_else(|| json_str(&data, &["name"]))
            .unwrap_or("")
            .trim()
            .to_string();
        if name.is_empty() {
            mapped.skip("combo", "(no name)", "combo row has no name");
            continue;
        }
        let mut targets: Vec<ComboTarget> = Vec::new();
        for key in [
            "targets",
            "steps",
            "models",
            "providers",
            "entries",
            "chain",
        ] {
            if let Some(list) = data.get(key).and_then(Value::as_array) {
                if !list.is_empty() {
                    targets = list
                        .iter()
                        .filter_map(|e| map_combo_step(e, remap))
                        .collect();
                    break;
                }
            }
        }
        if targets.is_empty() {
            mapped.skip("combo", &name, "combo has no mappable steps");
            continue;
        }
        let strategy_raw = json_str(&data, &["strategy", "routingStrategy"])
            .or_else(|| row_str(row, &["strategy"]))
            .unwrap_or("priority")
            .to_ascii_lowercase()
            .replace('_', "-");
        let strategy =
            if let Some(canonical) = crate::router::combo::try_normalize_strategy(&strategy_raw) {
                if canonical != strategy_raw {
                    mapped.warnings.push(format!(
                        "combo {name}: legacy strategy \"{strategy_raw}\" migrated to \"{canonical}\""
                    ));
                }
                canonical.to_string()
            } else {
                mapped.warnings.push(format!(
                    "combo {name}: unknown strategy \"{strategy_raw}\" imported as priority"
                ));
                "priority".to_string()
            };
        let combo = ManagedCombo {
            id: row_str(row, &["id"])
                .map(str::to_string)
                .unwrap_or_else(|| format!("combo_{}", crate::server::security::random_id(8))),
            name: name.clone(),
            description: json_str(&data, &["description"])
                .or_else(|| row_str(row, &["description"]))
                .map(str::to_string),
            strategy: Some(strategy),
            providers: targets.iter().map(|t| t.target.clone()).collect(),
            models: Vec::new(),
            targets,
            enabled: row_bool(row, &["is_active", "enabled"])
                .or_else(|| data.get("enabled").and_then(Value::as_bool))
                .or_else(|| data.get("isActive").and_then(Value::as_bool))
                .unwrap_or(true),
            default_model: None,
            tags: data
                .get("tags")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            max_retries: data
                .get("maxRetries")
                .or_else(|| data.get("max_retries"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(5) as u32,
            retry_delay_ms: data
                .get("retryDelayMs")
                .or_else(|| data.get("retry_delay_ms"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(30_000),
            failover_on_429: data
                .get("failoverOn429")
                .or_else(|| data.get("failover_on_429"))
                .and_then(Value::as_bool)
                .unwrap_or(true),
            created_at_ms: timestamp_ms(row_str(row, &["created_at", "createdAt"])).unwrap_or(0),
        };
        match validate_combo(&combo) {
            Ok(()) => {
                mapped.combos.push(combo);
                mapped.imported.combos += 1;
            }
            Err(e) => mapped.skip("combo", &name, e),
        }
    }
}

fn is_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit())
}

fn map_api_keys(decryptor: &mut Decryptor, rows: &[Row], mapped: &mut Mapped) {
    for row in rows {
        let name = row_str(row, &["name"])
            .unwrap_or("imported key")
            .to_string();
        let stored = row_str(row, &["key", "api_key", "secret"]);
        let Some(stored) = stored else {
            mapped.skip("api_key", &name, "row carries no key material");
            continue;
        };
        // Hash-only rows: the stored value IS the SHA-256 fingerprint (it
        // equals key_hash, or is a bare 64-hex digest with no raw secret).
        // There is nothing to recover; report instead of importing a key
        // that can never authenticate.
        let key_hash = row_str(row, &["key_hash", "keyHash"]);
        let hash_only = !stored.starts_with(ENC_PREFIX)
            && (key_hash.is_some_and(|h| h.eq_ignore_ascii_case(stored))
                || stored.to_ascii_lowercase().starts_with("sha256:")
                || (key_hash.is_none() && is_sha256_hex(stored)));
        if hash_only {
            mapped.skip(
                "api_key",
                &name,
                "hash-only row: raw key is not stored in the database and cannot be recovered",
            );
            continue;
        }
        let Some(raw_key) = decryptor.credential(Some(stored)) else {
            // Undecryptable envelope: tally already bumped, import blocks.
            mapped.skip(
                "api_key",
                &name,
                "key is encrypted and could not be decrypted with the supplied STORAGE_ENCRYPTION_KEY",
            );
            continue;
        };
        let id = row_str(row, &["id"])
            .map(str::to_string)
            .unwrap_or_else(|| format!("key_{}", crate::server::security::random_id(8)));
        let string_list = |keys: &[&str]| -> Vec<String> {
            for key in keys {
                if let Some(list) = row.get(*key).and_then(Value::as_array) {
                    return list
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                }
                if let Some(parsed) = parse_json_text(row_str(row, &[key])) {
                    if let Some(list) = parsed.as_array() {
                        return list
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect();
                    }
                }
            }
            Vec::new()
        };
        let entry = ApiKeyEntry {
            id,
            name,
            key: raw_key,
            model_access_mode: row_str(row, &["model_access_mode", "modelAccessMode"])
                .unwrap_or("")
                .to_string(),
            allowed_models: string_list(&["allowed_models", "allowedModels"]),
            allowed_combos: string_list(&["allowed_combos", "allowedCombos"]),
            // No TS field by this name is known (parity gap: TS keys
            // scope by model/combo only); map it if a future/other
            // export carries it rather than dropping a restriction.
            allowed_providers: crate::server::security::normalize_allowed_providers(
                string_list(&["allowed_providers", "allowedProviders"]),
            ),
            role: row_str(row, &["role"]).unwrap_or("").to_string(),
            enabled: row_bool(row, &["is_active", "isActive", "enabled"]).unwrap_or(true),
            no_log: row_bool(row, &["no_log", "noLog"]).unwrap_or(false),
            allow_usage_command: row_bool(row, &["allow_usage_command", "allowUsageCommand"])
                .unwrap_or(false),
            usage_limit_enabled: row_bool(row, &["usage_limit_enabled", "usageLimitEnabled"])
                .unwrap_or(false),
            daily_usage_limit_usd: row
                .get("daily_usage_limit_usd")
                .or_else(|| row.get("dailyLimitUsd"))
                .and_then(Value::as_f64),
            weekly_usage_limit_usd: row
                .get("weekly_usage_limit_usd")
                .or_else(|| row.get("weeklyLimitUsd"))
                .and_then(Value::as_f64),
            chaos_mode_enabled: row_bool(row, &["chaos_mode_enabled", "chaosModeEnabled"])
                .unwrap_or(false),
            key_type: row_str(row, &["key_type", "keyType", "type"])
                .unwrap_or("")
                .to_string(),
            expires_at_ms: timestamp_ms(row_str(row, &["expires_at", "expiresAt"])),
            cost_usd: 0.0,
            daily_spent_usd: 0.0,
            weekly_spent_usd: 0.0,
            spend_day: 0,
            spend_week: 0,
            unpriced_requests: 0,
            created_at_ms: timestamp_ms(row_str(row, &["created_at", "createdAt"])).unwrap_or(0),
            last_used_at_ms: timestamp_ms(row_str(row, &["last_used_at", "lastUsedAt"])),
            total_requests: 0,
        };
        mapped.api_keys.push(entry);
        mapped.imported.api_keys += 1;
    }
}

/// Settings keys this gateway has an equivalent for. Everything else in the
/// TS settings namespace is counted and reported once, not silently dropped.
/// Usage rows are operator-scale-plus: a busy gateway writes one per
/// request, so the config-table row cap does not apply. This bound only
/// stops a pathological file from exhausting memory while mapping.
const MAX_USAGE_ROWS: usize = 2_000_000;

/// Columns worth reading from either usage table. Selecting named columns
/// (never `*`) keeps call-log request/response bodies out of memory on
/// multi-gigabyte backups.
const USAGE_COLUMNS: &[&str] = &[
    "id",
    "timestamp",
    "created_at",
    "provider",
    "model",
    "requested_model",
    "connection_id",
    "account",
    "account_label",
    "api_key_name",
    "api_key_id",
    "combo_name",
    "combo_id",
    "endpoint",
    "path",
    "status",
    "success",
    "error_code",
    "latency_ms",
    "duration",
    "duration_ms",
    "tokens_input",
    "tokens_in",
    "tokens_output",
    "tokens_out",
    "tokens_cache_read",
    "tokens_cache_creation",
    "tokens_reasoning",
    "tokens_compressed",
    "tokens_saved",
    "compression_tokens_saved",
    "cached_tokens",
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
    "stream",
    "is_stream",
];

/// TS alive predicate (`proxies/guards.ts`): these statuses never resolve.
fn proxy_status_alive(status: Option<&str>) -> bool {
    !matches!(
        status.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("inactive" | "error" | "disabled" | "dead" | "down")
    )
}

/// Build the stored-pool URL from TS `type`/`host`/`port`. Host is normally
/// bare; a full URL or a bracketless IPv6 literal is tolerated because
/// hand-imported rows carry both.
fn proxy_url_from_parts(kind: ProxyKind, host: &str, port: Option<i64>) -> Result<String, String> {
    let host = host.trim().trim_end_matches('/');
    if host.is_empty() {
        return Err("proxy row has no host".to_string());
    }
    if host.contains("://") {
        return Ok(host.to_string());
    }
    let bracketed = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    match kind {
        ProxyKind::CfRelay => Ok(match port {
            Some(p) if p > 0 && p != 443 => format!("https://{bracketed}:{p}"),
            _ => format!("https://{bracketed}"),
        }),
        ProxyKind::Http | ProxyKind::Socks5 => {
            let scheme = if kind == ProxyKind::Http {
                "http"
            } else {
                "socks5h"
            };
            match port {
                Some(p) if (1..=65535).contains(&p) => Ok(format!("{scheme}://{bracketed}:{p}")),
                _ => Err(format!("proxy port {:?} is not usable", port)),
            }
        }
    }
}

/// Relay credential from the notes JSON (`relayAuthEnc` envelope, or legacy
/// plaintext `relayAuth`). Notes themselves are never copied anywhere: for
/// relay rows they are credential storage, not operator text we can keep.
fn relay_token(decryptor: &mut Decryptor, notes: Option<&str>) -> Option<String> {
    let parsed = parse_json_text(notes)?;
    if let Some(plain) = json_str(&parsed, &["relayAuth"]) {
        if !plain.starts_with(ENC_PREFIX) && !is_legacy_envelope(plain) {
            return decryptor.credential(Some(plain));
        }
    }
    let enc = json_str(&parsed, &["relayAuthEnc", "relayAuth"])?;
    decryptor.credential(Some(enc))
}

/// Map `proxy_registry` rows into stored-pool records. Returns TS id →
/// imported record (deduplicated: a second row for the same exit resolves
/// to the first record, so assignments to either id land on one proxy).
fn map_proxies(
    decryptor: &mut Decryptor,
    rows: &[Row],
    mapped: &mut Mapped,
) -> HashMap<String, Proxy> {
    let mut by_ts_id: HashMap<String, Proxy> = HashMap::new();
    let mut family_ignored = 0usize;
    for row in rows {
        let name = row_str(row, &["name"])
            .unwrap_or("(unnamed proxy)")
            .to_string();
        let Some(id) = row_str(row, &["id"]).map(str::to_string) else {
            mapped.skip("proxy", &name, "proxy row has no id");
            continue;
        };
        let type_raw = row_str(row, &["type", "kind"])
            .unwrap_or("http")
            .to_ascii_lowercase();
        let (kind, scheme_override) = match type_raw.as_str() {
            "http" => (ProxyKind::Http, None),
            "https" => (ProxyKind::Http, Some("https")),
            "socks5" | "socks5h" => (ProxyKind::Socks5, None),
            "cloudflare" | "cf_relay" | "cfrelay" | "cf_worker" => (ProxyKind::CfRelay, None),
            "deno" | "vercel" => {
                mapped.skip(
                    "proxy",
                    &name,
                    format!("{type_raw} relays are not supported by this gateway (only Cloudflare relays and http/socks5 tunnels)"),
                );
                continue;
            }
            other => {
                mapped.skip("proxy", &name, format!("unknown proxy type \"{other}\""));
                continue;
            }
        };
        let host = row_str(row, &["host", "url", "address"]).unwrap_or("");
        let mut url = match proxy_url_from_parts(kind, host, row_i64(row, &["port"])) {
            Ok(url) => url,
            Err(e) => {
                mapped.skip("proxy", &name, e);
                continue;
            }
        };
        if let Some(scheme) = scheme_override {
            if let Some(rest) = url.strip_prefix("http://") {
                url = format!("{scheme}://{rest}");
            }
        }
        // Username is stored plaintext in TS; only an envelope needs the
        // decryptor (and its tally). Password is a secret column: envelope
        // or plaintext, tallied and blocking exactly like provider keys.
        let username = match row_str(row, &["username", "user"]) {
            Some(raw) if raw.starts_with(ENC_PREFIX) || is_legacy_envelope(raw) => {
                decryptor.credential(Some(raw))
            }
            other => other.map(str::to_string),
        };
        let (password, token) = if kind == ProxyKind::CfRelay {
            (None, relay_token(decryptor, row_str(row, &["notes"])))
        } else {
            (
                decryptor.credential(row_str(row, &["password", "pass"])),
                None,
            )
        };
        if kind == ProxyKind::CfRelay && token.is_none() {
            mapped.warnings.push(format!(
                "proxy \"{name}\": Cloudflare relay imported without a relay token; \
                 re-deploy or re-enter it before relying on this exit"
            ));
        }
        if row_str(row, &["family"]).is_some_and(|f| !f.eq_ignore_ascii_case("auto")) {
            family_ignored += 1;
        }
        let mut proxy = Proxy {
            id: id.clone(),
            name: name.clone(),
            kind,
            url,
            username: if kind == ProxyKind::CfRelay {
                None
            } else {
                username
            },
            password,
            relay_token: token,
            enabled: proxy_status_alive(row_str(row, &["status"])),
            last_ok_ms: None,
            last_error: None,
            latency_ms: None,
        };
        if let Err(e) = proxy.normalize() {
            mapped.skip("proxy", &name, format!("not importable: {e}"));
            continue;
        }
        // Same exit under a second registry id: one pool record, both ids
        // resolve to it. Credentials are part of the exit identity: two
        // relays on one origin with different tokens (or a tokenless
        // duplicate) must not collapse onto the first record's token.
        if let Some(existing) = mapped.proxies.iter().find(|p| {
            p.kind == proxy.kind
                && p.url == proxy.url
                && p.username == proxy.username
                && p.password == proxy.password
                && p.relay_token == proxy.relay_token
        }) {
            by_ts_id.insert(id, existing.clone());
            continue;
        }
        by_ts_id.insert(id, proxy.clone());
        mapped.proxies.push(proxy);
        mapped.imported.proxies += 1;
    }
    if family_ignored > 0 {
        mapped.warnings.push(format!(
            "{family_ignored} proxy row(s) carry an address-family policy (ipv4/ipv6) \
             this gateway does not model; imported without it"
        ));
    }
    by_ts_id
}

/// Map `proxy_assignments` by scope. A scope may hold a pool (position
/// order); this gateway keeps one exit per scope, so the first alive
/// member wins and the rest are reported, not dropped silently.
#[allow(clippy::too_many_arguments)]
fn map_proxy_assignments(
    rows: &[Row],
    imported: &HashMap<String, Proxy>,
    existing_pool: &HashMap<String, Proxy>,
    remap: &HashMap<String, String>,
    valid_connection_ids: &HashSet<String>,
    mapped: &mut Mapped,
) {
    if !mapped.proxy_enabled_global && !rows.is_empty() {
        mapped.warnings.push(
            "proxyEnabled is off in the TypeScript settings: assignments imported as configured              but proxies stay off until enabled on the Proxies page"
                .to_string(),
        );
    }
    // Group by (scope, scope_id), pool order = position then row id.
    let mut ordered: Vec<&Row> = rows.iter().collect();
    ordered.sort_by(|a, b| {
        let pa = row_i64(a, &["position"]).unwrap_or(0);
        let pb = row_i64(b, &["position"]).unwrap_or(0);
        pa.cmp(&pb).then_with(|| {
            row_i64(a, &["id"])
                .unwrap_or(0)
                .cmp(&row_i64(b, &["id"]).unwrap_or(0))
        })
    });
    let mut settled: HashSet<(String, String)> = HashSet::new();
    for row in ordered {
        let scope_raw = row_str(row, &["scope"])
            .unwrap_or("global")
            .to_ascii_lowercase();
        let scope = match scope_raw.as_str() {
            "global" => "global",
            "provider" => "provider",
            "account" | "key" => "account",
            "combo" => "combo",
            other => {
                mapped.skip(
                    "proxy_assignment",
                    other,
                    "unknown assignment scope; not imported",
                );
                continue;
            }
        };
        let scope_id = row_str(row, &["scope_id", "scopeId"])
            .filter(|s| *s != "__global__")
            .map(str::to_string);
        let label = match &scope_id {
            Some(id) => format!("{scope}:{id}"),
            None => scope.to_string(),
        };
        if scope == "combo" {
            mapped.skip(
                "proxy_assignment",
                &label,
                "combo-scope proxy assignments have no equivalent in this gateway; assign the proxy to the provider instead",
            );
            continue;
        }
        if scope != "global" && scope_id.is_none() {
            mapped.skip("proxy_assignment", &label, "assignment has no scope id");
            continue;
        }
        let key = (scope.to_string(), scope_id.clone().unwrap_or_default());
        if settled.contains(&key) {
            mapped.skip(
                "proxy_assignment",
                &label,
                "extra pool member for this scope; this gateway keeps one exit per scope (the proxy itself is in the pool)",
            );
            continue;
        }
        let Some(proxy_id) = row_str(row, &["proxy_id", "proxyId"]) else {
            mapped.skip("proxy_assignment", &label, "assignment names no proxy");
            continue;
        };
        let Some(proxy) = imported
            .get(proxy_id)
            .or_else(|| existing_pool.get(proxy_id))
        else {
            mapped.skip(
                "proxy_assignment",
                &label,
                "assigned proxy was not imported (see skipped proxies)",
            );
            continue;
        };
        if !proxy.enabled {
            mapped.skip(
                "proxy_assignment",
                &label,
                format!("assigned proxy \"{}\" is disabled/dead in the registry; assignment not activated", proxy.name),
            );
            continue;
        }
        let applied = match scope {
            "provider" => {
                let provider = remap
                    .get(scope_id.as_deref().unwrap_or_default())
                    .cloned()
                    .unwrap_or_else(|| scope_id.clone().unwrap_or_default());
                mapped.provider_proxies.insert(provider, proxy.id.clone());
                true
            }
            "global" => {
                if proxy.kind == ProxyKind::CfRelay {
                    mapped.warnings.push(format!(
                        "global proxy \"{}\" is a Cloudflare relay: imported as the upstream chain (Settings has no relay fallback URL)",
                        proxy.name
                    ));
                    mapped.global_egress = Some(GlobalEgress::Chain(proxy.id.clone()));
                } else {
                    match proxy
                        .dial_url()
                        .map(|u| u.trim_end_matches('/').to_string())
                    {
                        Ok(url) => {
                            mapped.warnings.push(format!(
                                "global proxy \"{}\" imported as the default egress proxy (Settings → Routing defaults)",
                                proxy.name
                            ));
                            mapped.global_egress = Some(GlobalEgress::Url(url));
                        }
                        Err(e) => mapped.skip("proxy_assignment", &label, e),
                    }
                }
                mapped.global_egress.is_some()
            }
            _ => {
                // account scope
                let conn_id = scope_id.clone().unwrap_or_default();
                if mapped.connection_proxy_disabled.contains(&conn_id) {
                    mapped.skip(
                        "proxy_assignment",
                        &label,
                        "connection has proxying disabled (proxy_enabled=0); assignment not activated",
                    );
                    false
                } else if !valid_connection_ids.contains(&conn_id) {
                    mapped.skip(
                        "proxy_assignment",
                        &label,
                        "assigned connection is not in this import or gateway",
                    );
                    false
                } else if proxy.kind == ProxyKind::CfRelay {
                    mapped.account_proxy_pins.push((conn_id, proxy.id.clone()));
                    true
                } else {
                    match proxy
                        .dial_url()
                        .map(|u| u.trim_end_matches('/').to_string())
                    {
                        Ok(url) => {
                            mapped.account_proxies.push((conn_id, url));
                            true
                        }
                        Err(e) => {
                            mapped.skip("proxy_assignment", &label, e);
                            false
                        }
                    }
                }
            }
        };
        if applied {
            settled.insert(key);
            mapped.imported.proxy_assignments += 1;
        }
    }
}

fn usage_status(row: &Row) -> u16 {
    if let Some(n) = row_i64(row, &["status"]) {
        if (100..=599).contains(&n) {
            return n as u16;
        }
    }
    match row_str(row, &["status"])
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("success" | "ok" | "completed") => 200,
        Some("rate_limited" | "rate-limited") => 429,
        Some("timeout") => 504,
        Some("cancelled" | "canceled") => 499,
        Some(_) => 500,
        None => match row_bool(row, &["success"]) {
            Some(false) => 500,
            _ => 200,
        },
    }
}

fn usage_tokens(row: &Row, keys: &[&str]) -> u64 {
    row_i64(row, keys).map(|n| n.max(0) as u64).unwrap_or(0)
}

/// Map TS usage rows onto durable history records.
///
/// Source choice: `usage_history` is the per-request usage roll-up the TS
/// analytics read, so it wins when it has rows; `call_logs` (same requests,
/// richer per-call detail, bodies excluded here) is the fallback when it
/// is all the database carries. Importing both would double-count every
/// request, so exactly one source is read and the report says which.
///
/// Dedupe identity is a content hash over the mapped fields plus the
/// source table/id, stored as `source_key`: re-importing the same backup
/// inserts nothing, while a different install's rows (autoincrement ids
/// collide across installs) still land.
fn map_usage(
    conn: &rusqlite::Connection,
    nodes: &HashMap<String, NodeInfo>,
    mapped: &mut Mapped,
) -> Result<(), ImportError> {
    let count_of = |table: &str| -> usize {
        if !table_exists(conn, table) {
            return 0;
        }
        conn.query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |r| {
            r.get::<_, i64>(0)
        })
        .map(|n| n.max(0) as usize)
        .unwrap_or(0)
    };
    let usage_rows = count_of("usage_history");
    let call_rows = count_of("call_logs");
    let (table, found) = if usage_rows > 0 {
        ("usage_history", usage_rows)
    } else if call_rows > 0 {
        ("call_logs", call_rows)
    } else {
        return Ok(());
    };
    if found > MAX_USAGE_ROWS {
        return Err(ImportError::bad(format!(
            "table {table} has {found} usage rows (cap {MAX_USAGE_ROWS}); \
             refusing to import a database this large"
        )));
    }
    mapped.counts.usage_history = found;
    mapped.usage_source = Some(table);
    if usage_rows > 0 && call_rows > 0 {
        mapped.warnings.push(format!(
            "usage imported from usage_history ({usage_rows} rows); call_logs \
             ({call_rows} rows) describes the same requests and was not \
             imported separately, to avoid double-counting"
        ));
    }

    let present: HashSet<String> = {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info(\"{table}\")"))
            .map_err(|e| ImportError::bad(format!("could not read table {table}: {e}")))?;
        let cols = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| ImportError::bad(format!("could not read table {table}: {e}")))?;
        let mut set = HashSet::new();
        for col in cols {
            set.insert(
                col.map_err(|e| ImportError::bad(format!("could not read table {table}: {e}")))?,
            );
        }
        set
    };
    let selected: Vec<&str> = USAGE_COLUMNS
        .iter()
        .copied()
        .filter(|c| present.contains(*c))
        .collect();
    if selected.is_empty() {
        mapped.warnings.push(format!(
            "{table} has no recognisable usage columns; usage stats not imported"
        ));
        return Ok(());
    }
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {} FROM \"{table}\" ORDER BY timestamp",
            selected
                .iter()
                .map(|c| format!("\"{c}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ))
        .or_else(|_| {
            conn.prepare(&format!(
                "SELECT {} FROM \"{table}\"",
                selected
                    .iter()
                    .map(|c| format!("\"{c}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })
        .map_err(|e| ImportError::bad(format!("could not read table {table}: {e}")))?;
    let mut query = stmt
        .query([])
        .map_err(|e| ImportError::bad(format!("could not read table {table}: {e}")))?;
    while let Some(raw) = query
        .next()
        .map_err(|e| ImportError::bad(format!("could not read table {table}: {e}")))?
    {
        let mut row = Map::new();
        for (idx, column) in selected.iter().enumerate() {
            let value = cell_value(table, column, raw.get_ref(idx))?;
            row.insert(column.to_string(), value);
        }
        let id_label = row_str(&row, &["id"])
            .map(str::to_string)
            .or_else(|| row_i64(&row, &["id"]).map(|n| n.to_string()))
            .unwrap_or_else(|| "(no id)".to_string());
        let ts_ms = timestamp_ms(row_str(&row, &["timestamp", "created_at"])).or_else(|| {
            row_i64(&row, &["timestamp", "created_at"]).and_then(|n| {
                if n > 10_000_000_000 {
                    Some(n as u128)
                } else if n > 0 {
                    Some((n as u128) * 1000)
                } else {
                    None
                }
            })
        });
        let Some(ts_ms) = ts_ms else {
            mapped.skip("usage_history", &id_label, "row has no readable timestamp");
            continue;
        };
        let provider_raw = row_str(&row, &["provider"]).map(str::to_string);
        let provider = provider_raw.as_ref().map(|p| {
            nodes
                .get(p)
                .map(|n| n.provider_id.clone())
                .unwrap_or_else(|| p.clone())
        });
        let routed_model = row_str(&row, &["model"]).map(str::to_string);
        let model = row_str(&row, &["requested_model"])
            .map(str::to_string)
            .or_else(|| routed_model.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let combo = row_str(&row, &["combo_name", "combo_id"]).map(str::to_string);
        let tokens_saved = row_i64(
            &row,
            &[
                "tokens_compressed",
                "tokens_saved",
                "compression_tokens_saved",
            ],
        )
        .unwrap_or(0)
        .max(0);
        let prompt_tokens = usage_tokens(&row, &["tokens_input", "tokens_in"]);
        let completion_tokens = usage_tokens(&row, &["tokens_output", "tokens_out"]);
        let cache_read_tokens = usage_tokens(
            &row,
            &[
                "tokens_cache_read",
                "cache_read_input_tokens",
                "cached_tokens",
            ],
        );
        let cache_write_tokens = usage_tokens(
            &row,
            &["tokens_cache_creation", "cache_creation_input_tokens"],
        );
        let reasoning_tokens = usage_tokens(&row, &["tokens_reasoning"]);
        let status = usage_status(&row);
        let latency_ms = usage_tokens(&row, &["latency_ms", "duration_ms", "duration"]);
        let account =
            row_str(&row, &["account_label", "account", "connection_id"]).map(str::to_string);
        let requester = row_str(&row, &["api_key_name", "api_key_id"]).map(str::to_string);
        let endpoint = row_str(&row, &["endpoint", "path"])
            .unwrap_or_default()
            .to_string();

        // Content-hash dedupe identity (see fn doc). `boot = 1` is the
        // reserved import boot (native boots are epoch ms); `seq` derives
        // from the same hash so the (boot, seq) index also dedupes.
        let canonical = format!(
            "{table}|{id_label}|{ts_ms}|{}|{model}|{}|{status}|{latency_ms}|\
             {prompt_tokens}|{completion_tokens}|{cache_read_tokens}|\
             {cache_write_tokens}|{reasoning_tokens}|{}|{}",
            provider.as_deref().unwrap_or(""),
            routed_model.as_deref().unwrap_or(""),
            account.as_deref().unwrap_or(""),
            combo.as_deref().unwrap_or(""),
        );
        let digest = {
            use sha2::{Digest, Sha256};
            Sha256::digest(canonical.as_bytes())
        };
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let seq = u64::from_be_bytes(digest[..8].try_into().unwrap()) & (i64::MAX as u64);

        if mapped.usage.len() % 5000 == 0 {
            set_progress(false, "mapping_usage", mapped.usage.len(), found);
        }
        mapped.usage.push(crate::history::HistoryRecord {
            v: crate::history::SCHEMA_VERSION,
            seq,
            boot: 1,
            ts_iso: String::new(),
            ts_ms,
            model,
            combo_known: combo.is_some(),
            combo,
            routed_model,
            provider,
            account,
            requester,
            endpoint,
            reasoning_effort: None,
            client_ip: None,
            status,
            latency_ms,
            tokens_saved,
            compressed: tokens_saved > 0,
            prompt_tokens,
            completion_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens,
            neurons: 0.0,
            stream: row_bool(&row, &["stream", "is_stream"]).unwrap_or(false),
            selection_reason: None,
            is_fallback: None,
            source_key: Some(format!("ts-import:{hex}")),
            request_id: String::new(),
        });
    }
    mapped.imported.usage_history = mapped.usage.len();
    Ok(())
}

/// Collapse warnings that differ only in quoted values / leading names
/// into one line with a count, so 90 identical notes read once.
fn group_warnings(warnings: &[String]) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    let mut counts: HashMap<String, (String, usize)> = HashMap::new();
    for warning in warnings {
        let mut key = String::new();
        let mut quoted = false;
        for ch in warning.chars() {
            if ch == '"' {
                quoted = !quoted;
                if quoted {
                    key.push_str("\"…\"");
                }
            } else if !quoted {
                key.push(ch);
            }
        }
        // Drop a leading "combo NAME:" / "provider NAME:" / "settings KEY:".
        if let Some((head, rest)) = key.split_once(": ") {
            if head.split_whitespace().count() == 2 {
                key = format!("{}: {rest}", head.split_whitespace().next().unwrap_or(""));
            }
        }
        match counts.get_mut(&key) {
            Some((_, n)) => *n += 1,
            None => {
                order.push(key.clone());
                counts.insert(key, (warning.clone(), 1));
            }
        }
    }
    order
        .iter()
        .map(|key| {
            let (first, n) = &counts[key];
            if *n > 1 {
                format!("{first} (×{n})")
            } else {
                first.clone()
            }
        })
        .collect()
}

/// Namespaces that are runtime caches/bookkeeping in the TS gateway:
/// they rebuild themselves from live traffic and discovery, so importing
/// them would only restore stale state. (`providerLimitsCache` is a
/// fetched upstream-quota snapshot, not operator budgets — this gateway
/// refetches it; `syncedAvailableModels` is the one cache worth seeding,
/// handled below, because it makes the model list useful before the
/// first sync.)
const TRANSIENT_NAMESPACES: &[&str] = &[
    "arena_elo",
    "discoveryState",
    "free_proxies",
    "gemini_thought_signatures",
    "lkgp",
    "providerLimitsCache",
    "scheduler",
    "usageRollup",
    "walMaintenance",
    "apiKeySelfService",
];

/// Namespaces whose values are host identity or secret material. They
/// must never migrate: this gateway has its own session secrets, and the
/// TS host id is explicitly not supposed to follow an imported account.
const NEVER_IMPORT_NAMESPACES: &[&str] = &["secrets", "chatgpt", "proxyTraffic"];

fn kv_value(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_string()))
}

fn kv_i64(value: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|k| match value.get(*k) {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    })
}

fn kv_bool(value: &Value, keys: &[&str]) -> Option<bool> {
    keys.iter().find_map(|k| match value.get(*k) {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::Number(n)) => n.as_i64().map(|n| n != 0),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    })
}

/// One model entry from a custom/synced/compat list: a bare id string or
/// an object carrying the id plus capability hints.
fn model_entry(entry: &Value) -> Option<(String, crate::registry::ModelMetadata, bool)> {
    let mut metadata = crate::registry::ModelMetadata::default();
    match entry {
        Value::String(id) => {
            let id = id.trim();
            (!id.is_empty()).then(|| (id.to_string(), metadata, false))
        }
        Value::Object(_) => {
            let id = json_str(entry, &["id", "model", "name"])?.to_string();
            metadata.context_window = kv_i64(
                entry,
                &[
                    "inputTokenLimit",
                    "contextWindow",
                    "context_window",
                    "contextLength",
                ],
            )
            .filter(|n| *n > 0);
            metadata.max_output_tokens = kv_i64(
                entry,
                &["outputTokenLimit", "maxOutputTokens", "max_tokens"],
            )
            .filter(|n| *n > 0);
            metadata.supports_vision = kv_bool(entry, &["supportsVision"]);
            metadata.supports_tools = kv_bool(entry, &["supportsTools"]);
            metadata.supports_reasoning =
                kv_bool(entry, &["supportsThinking", "supportsReasoning"]);
            let hidden = kv_bool(entry, &["isHidden", "hidden"]).unwrap_or(false)
                || entry
                    .get("hiddenModalities")
                    .and_then(|m| m.get("chat"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                || json_str(entry, &["visibility"])
                    .is_some_and(|v| v.eq_ignore_ascii_case("hidden"));
            Some((id, metadata, hidden))
        }
        _ => None,
    }
}

fn model_entries(value: &Value) -> Vec<(String, crate::registry::ModelMetadata, bool)> {
    match value {
        Value::Array(items) => items.iter().filter_map(model_entry).collect(),
        Value::Object(map) => map
            .iter()
            .filter_map(|(id, entry)| {
                // `{modelId: {...}}` maps: the key is the id when the
                // value does not repeat it.
                model_entry(entry).or_else(|| {
                    let id = id.trim();
                    (!id.is_empty()).then(|| {
                        (
                            id.to_string(),
                            crate::registry::ModelMetadata::default(),
                            false,
                        )
                    })
                })
            })
            .collect(),
        Value::String(_) => model_entry(value).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// A legacy `proxyConfig` ProxyValue: a URL string, or
/// `{type, host, port, username, password}`. Returns the stored record;
/// the password goes through the decryptor (envelope or plaintext, same
/// tally/block rules as registry proxies) and is never logged.
fn legacy_proxy_record(
    decryptor: &mut Decryptor,
    id: String,
    name: String,
    value: &Value,
) -> Result<Proxy, String> {
    if let Some(url) = value.as_str().map(str::trim).filter(|u| !u.is_empty()) {
        let kind = if url.starts_with("socks5://") || url.starts_with("socks5h://") {
            ProxyKind::Socks5
        } else {
            ProxyKind::Http
        };
        let mut proxy = Proxy {
            id,
            name,
            kind,
            url: url.to_string(),
            username: None,
            password: None,
            relay_token: None,
            enabled: true,
            last_ok_ms: None,
            last_error: None,
            latency_ms: None,
        };
        proxy.normalize()?;
        return Ok(proxy);
    }
    let type_raw = json_str(value, &["type", "kind"])
        .unwrap_or("http")
        .to_ascii_lowercase();
    let kind = match type_raw.as_str() {
        "http" | "https" => ProxyKind::Http,
        "socks5" | "socks5h" => ProxyKind::Socks5,
        "cloudflare" | "cf_relay" | "cfrelay" | "cf_worker" => ProxyKind::CfRelay,
        other => return Err(format!("unknown proxy type \"{other}\"")),
    };
    let host = json_str(value, &["host", "url", "address"]).unwrap_or("");
    let url = proxy_url_from_parts(kind, host, kv_i64(value, &["port"]))?;
    let username = json_str(value, &["username", "user"]).map(str::to_string);
    // A legacy relay carries its token the same places a registry row
    // does — `relayAuth`/`relayAuthEnc`, on the value or inside its
    // notes JSON. Dropping it here imported a relay that could only
    // ever answer 401 at the worker.
    let (password, token) = if kind == ProxyKind::CfRelay {
        let mut notes = match value.get("notes") {
            Some(Value::String(raw)) => parse_json_text(Some(raw))
                .and_then(|parsed| parsed.as_object().cloned())
                .unwrap_or_default(),
            Some(Value::Object(map)) => map.clone(),
            _ => Map::new(),
        };
        for key in ["relayAuth", "relayAuthEnc"] {
            if let Some(raw) = json_str(value, &[key]) {
                notes.insert(key.to_string(), json!(raw));
            }
        }
        let notes = Value::Object(notes).to_string();
        (None, relay_token(decryptor, Some(&notes)))
    } else {
        (
            decryptor.credential(json_str(value, &["password", "pass"])),
            None,
        )
    };
    let mut proxy = Proxy {
        id,
        name,
        kind,
        url,
        username: if kind == ProxyKind::CfRelay {
            None
        } else {
            username
        },
        password,
        relay_token: token,
        enabled: true,
        last_ok_ms: None,
        last_error: None,
        latency_ms: None,
    };
    proxy.normalize()?;
    Ok(proxy)
}

fn map_settings(
    decryptor: &mut Decryptor,
    rows: &[Row],
    remap: &HashMap<String, String>,
    mapped: &mut Mapped,
) {
    let mut unknown: Vec<String> = Vec::new();
    let mut other_namespaces: HashMap<String, usize> = HashMap::new();
    let mut transient: HashMap<String, usize> = HashMap::new();
    let mut never_import: HashMap<String, usize> = HashMap::new();
    let mut feature_flags: Vec<String> = Vec::new();
    let mut compression_unmapped: Vec<String> = Vec::new();
    let mut compat_dropped: HashSet<String> = HashSet::new();
    let mut compression_mode_stacked = false;
    let mut compression_engines: Vec<String> = Vec::new();
    for row in rows {
        let namespace = row_str(row, &["namespace"]).unwrap_or("");
        let key = row_str(row, &["key"]).unwrap_or("");
        let raw_value = row_str(row, &["value"]).unwrap_or("");
        match namespace {
            "settings" | "databaseSettings" => {}
            "systemPrompt" | "system_prompt" => {
                if !raw_value.trim().is_empty() {
                    mapped.system_prompt = Some(raw_value.to_string());
                }
                continue;
            }
            "modelAliases" => {
                mapped.counts.model_aliases += 1;
                let value = kv_value(raw_value);
                let target = match &value {
                    Value::String(t) => Some(t.trim().to_string()),
                    Value::Object(_) => json_str(&value, &["target", "model", "value"])
                        .map(str::to_string)
                        .or_else(|| {
                            let provider = json_str(&value, &["provider", "providerId"])?;
                            let model = json_str(&value, &["modelId", "id"])?;
                            Some(format!("{provider}/{model}"))
                        }),
                    _ => None,
                };
                match target.filter(|t| !t.is_empty()) {
                    Some(target) => {
                        match crate::server::model_aliases::validate_alias(key, &target) {
                            Ok(()) => {
                                mapped.model_aliases.insert(key.to_string(), target);
                                mapped.imported.model_aliases += 1;
                            }
                            Err(e) => mapped.skip("model_alias", key, e),
                        }
                    }
                    None => mapped.skip(
                        "model_alias",
                        key,
                        "alias value is not a model string this gateway can route",
                    ),
                }
                continue;
            }
            "managedModelAliasNames" => {
                // Provenance for sync-generated aliases. The aliases
                // themselves import either way (clients may already call
                // them); the names only feed the report.
                let value = kv_value(raw_value);
                match &value {
                    Value::Array(items) => {
                        for item in items.iter().filter_map(Value::as_str) {
                            mapped.managed_alias_names.insert(item.to_string());
                        }
                    }
                    Value::String(name) => {
                        mapped.managed_alias_names.insert(name.clone());
                    }
                    _ => {
                        if key != "names" && !key.is_empty() {
                            mapped.managed_alias_names.insert(key.to_string());
                        }
                    }
                }
                continue;
            }
            "customModels" | "syncedAvailableModels" | "modelCompatOverrides" => {
                let value = kv_value(raw_value);
                let entries = model_entries(&value);
                if namespace == "modelCompatOverrides" {
                    if let Value::Array(items) = &value {
                        for item in items {
                            if let Value::Object(fields) = item {
                                for field in fields.keys() {
                                    if !matches!(
                                        field.as_str(),
                                        "id" | "model"
                                            | "name"
                                            | "isHidden"
                                            | "hidden"
                                            | "hiddenModalities"
                                            | "supportsVision"
                                    ) {
                                        compat_dropped.insert(field.clone());
                                    }
                                }
                            }
                        }
                    }
                }
                if entries.is_empty() {
                    continue;
                }
                // customModels/compat are keyed by provider; synced models
                // by `<providerId>:<connectionId>`.
                let (provider_key, connection_id) = match key.split_once(':') {
                    Some((provider, conn)) if namespace == "syncedAvailableModels" => {
                        (provider.to_string(), Some(conn.to_string()))
                    }
                    _ => (key.to_string(), None),
                };
                let provider = remap.get(&provider_key).cloned().unwrap_or(provider_key);
                let mut fanout = ModelFanout {
                    provider: provider.clone(),
                    connection_id,
                    models: Vec::new(),
                    hidden: Vec::new(),
                    metadata: HashMap::new(),
                    synced: namespace == "syncedAvailableModels",
                };
                for (id, metadata, hidden) in entries {
                    if namespace == "customModels" {
                        mapped.counts.custom_models += 1;
                        mapped.imported.custom_models += 1;
                    }
                    if namespace != "modelCompatOverrides" {
                        fanout.models.push(id.clone());
                    }
                    if hidden {
                        fanout.hidden.push(id.clone());
                    }
                    if metadata != crate::registry::ModelMetadata::default() {
                        if namespace == "modelCompatOverrides" && metadata.supports_vision.is_some()
                        {
                            let mut caps = crate::registry::ModelMetadata::default();
                            caps.supports_vision = metadata.supports_vision;
                            mapped.capability_overrides.push(
                                crate::server::capability_overrides::CapabilityOverride {
                                    provider: provider.clone(),
                                    model: id.clone(),
                                    capabilities: caps,
                                    updated_at_ms: 0,
                                },
                            );
                        }
                        fanout.metadata.insert(id, metadata);
                    }
                }
                mapped.model_fanouts.push(fanout);
                continue;
            }
            "compression" => {
                let value = kv_value(raw_value);
                let mapped_key = match key {
                    "enabled" => {
                        mapped
                            .settings_patch
                            .push(("compressionEnabled".to_string(), value.clone()));
                        Some("enabled")
                    }
                    "defaultMode" | "mode" => {
                        if value.as_str().is_some_and(|m| m == "stacked") {
                            compression_mode_stacked = true;
                        }
                        mapped
                            .settings_patch
                            .push(("compressionDefaultMode".to_string(), value.clone()));
                        Some("default_mode")
                    }
                    "autoTriggerMode" => Some("auto_trigger_mode"),
                    "autoTriggerTokens" => Some("auto_trigger_tokens"),
                    "preserveSystemPrompt" => Some("preserve_system_prompt"),
                    "minMessageLength" => Some("min_message_length"),
                    "stackedPipeline" | "pipeline" => Some("pipeline"),
                    "engines" => {
                        if let Value::Object(engines) = &value {
                            for (engine, config) in engines {
                                let enabled = config
                                    .get("enabled")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false);
                                if enabled {
                                    compression_engines.push(engine.clone());
                                }
                            }
                        }
                        None
                    }
                    "rtkConfig" => {
                        if let Some(lines) = kv_i64(&value, &["maxLines", "max_lines"]) {
                            mapped
                                .compression_patch
                                .push(("rtk_max_lines".to_string(), json!(lines)));
                            mapped.imported.settings += 1;
                        }
                        None
                    }
                    "cavemanConfig" => {
                        if let Some(intensity) = json_str(&value, &["intensity", "level"]) {
                            mapped
                                .compression_patch
                                .push(("caveman_intensity".to_string(), json!(intensity)));
                            mapped.imported.settings += 1;
                        }
                        None
                    }
                    _ => {
                        compression_unmapped.push(key.to_string());
                        None
                    }
                };
                if let Some(snake) = mapped_key {
                    // TS mode names this gateway removed map to the
                    // nearest surviving preset at parse time; a mode with
                    // no equivalent at all is reported, not guessed.
                    if matches!(snake, "default_mode" | "auto_trigger_mode") {
                        if let Some(mode) = value.as_str() {
                            if crate::compression::CompressionMode::parse(mode).is_none()
                                && mode != "stacked"
                            {
                                compression_unmapped.push(format!("{key}={mode}"));
                                continue;
                            }
                        }
                    }
                    mapped.compression_patch.push((snake.to_string(), value));
                    mapped.imported.settings += 1;
                }
                continue;
            }
            "proxyConfig" => {
                let value = kv_value(raw_value);
                match key {
                    "global" => {
                        match legacy_proxy_record(
                            decryptor,
                            "ts-legacy-global".to_string(),
                            "Imported global proxy".to_string(),
                            &value,
                        ) {
                            Ok(proxy) => {
                                if proxy.kind == ProxyKind::CfRelay {
                                    mapped.global_egress =
                                        Some(GlobalEgress::Chain(proxy.id.clone()));
                                    mapped.legacy_proxies.push(proxy);
                                } else {
                                    match proxy.dial_url() {
                                        Ok(url) => {
                                            mapped.global_egress = Some(GlobalEgress::Url(
                                                url.trim_end_matches('/').to_string(),
                                            ));
                                        }
                                        Err(e) => mapped.skip("proxy_assignment", "global", e),
                                    }
                                }
                            }
                            Err(e) => mapped.skip("proxy_assignment", "global", e),
                        }
                    }
                    "providers" => {
                        if let Value::Object(providers) = &value {
                            for (provider_key, proxy_value) in providers {
                                let provider = remap
                                    .get(provider_key)
                                    .cloned()
                                    .unwrap_or_else(|| provider_key.clone());
                                let id = format!("ts-legacy-{provider}");
                                match legacy_proxy_record(
                                    decryptor,
                                    id.clone(),
                                    format!("Imported proxy for {provider}"),
                                    proxy_value,
                                ) {
                                    Ok(proxy) => {
                                        mapped.legacy_proxies.push(proxy);
                                        mapped.legacy_provider_proxies.insert(provider, id);
                                    }
                                    Err(e) => mapped.skip("proxy_assignment", &provider, e),
                                }
                            }
                        }
                    }
                    other => {
                        mapped.skip(
                            "proxy_assignment",
                            other,
                            "legacy proxyConfig scope has no equivalent in this gateway",
                        );
                    }
                }
                continue;
            }
            "feature_flags" => {
                feature_flags.push(key.to_string());
                continue;
            }
            other if TRANSIENT_NAMESPACES.contains(&other) => {
                *transient.entry(other.to_string()).or_default() += 1;
                continue;
            }
            other if NEVER_IMPORT_NAMESPACES.contains(&other) => {
                *never_import.entry(other.to_string()).or_default() += 1;
                continue;
            }
            other => {
                *other_namespaces.entry(other.to_string()).or_default() += 1;
                continue;
            }
        }
        mapped.counts.settings += 1;
        let value: Value = serde_json::from_str(raw_value)
            .unwrap_or_else(|_| Value::String(raw_value.to_string()));
        match key {
            "defaultStrategy"
            | "comboStrategy"
            | "defaultComboStrategy"
            | "theme"
            | "locale"
            | "language"
            | "defaultCombo"
            | "compressionDefaultMode"
            | "defaultCompressionMode"
            | "egressProxyUrl"
            | "customSystemPrompt"
            | "systemPrompt" => {
                if key == "customSystemPrompt" || key == "systemPrompt" {
                    if let Some(text) = value.as_str().filter(|s| !s.trim().is_empty()) {
                        mapped.system_prompt = Some(text.to_string());
                    }
                } else {
                    mapped.settings_patch.push((key.to_string(), value));
                    mapped.imported.settings += 1;
                }
            }
            // Global proxy on/off: not a settings-document field here, but
            // it decides whether imported assignments activate at all.
            // The CORS allowlist is never imported: browser access to this
            // gateway is configured locally, with password confirmation.
            "corsAllowedOrigins" | "allowedOrigins" | "cors_allowed_origins" => {
                mapped.warnings.push(
                    "CORS allowed origins are not imported; configure them locally in Settings"
                        .to_string(),
                );
            }
            "proxyEnabled" => {
                mapped.proxy_enabled_global = value.as_bool().unwrap_or(true);
                mapped.imported.settings += 1;
            }
            "compressionEnabled"
            | "requestTimeoutMs"
            | "connectTimeoutMs"
            | "streamIdleTimeoutMs"
            | "heartbeatMs"
            | "sseHeartbeatIntervalMs"
            | "stickySessionWindowSeconds"
            | "sessionAffinityTtlMs"
            | "logRetentionDays"
            | "maxLogAgeDays"
            | "maxLogEntries"
            | "logPageSize"
            | "ringBufferSize"
            | "promptCacheEnabled"
            | "promptCacheStrategy" => {
                mapped.settings_patch.push((key.to_string(), value));
                mapped.imported.settings += 1;
            }
            _ => unknown.push(key.to_string()),
        }
    }
    if compression_mode_stacked
        && !mapped
            .compression_patch
            .iter()
            .any(|(key, _)| key == "pipeline")
        && !compression_engines.is_empty()
    {
        // `stacked` with no explicit pipeline: the enabled engines are
        // the pipeline, in the order this gateway can run them.
        let stages: Vec<String> = ["rtk", "standard", "caveman", "lrc"]
            .iter()
            .filter(|engine| {
                compression_engines
                    .iter()
                    .any(|e| e.eq_ignore_ascii_case(engine))
            })
            .map(|engine| {
                if *engine == "caveman" {
                    "standard".to_string()
                } else {
                    engine.to_string()
                }
            })
            .collect();
        if !stages.is_empty() {
            mapped
                .compression_patch
                .push(("pipeline".to_string(), json!(stages)));
        }
    }
    if !unknown.is_empty() {
        mapped.skip(
            "settings",
            &format!("{} keys", unknown.len()),
            format!(
                "no equivalent in this gateway: {}",
                unknown
                    .iter()
                    .take(12)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    }
    if !compression_unmapped.is_empty() {
        compression_unmapped.sort();
        compression_unmapped.dedup();
        mapped.warnings.push(format!(
            "compression settings with no equivalent here were not imported: {}",
            compression_unmapped.join(", ")
        ));
    }
    if !compat_dropped.is_empty() {
        let mut fields: Vec<String> = compat_dropped.into_iter().collect();
        fields.sort();
        mapped.warnings.push(format!(
            "model compat fields with no equivalent here were not imported: {}",
            fields.join(", ")
        ));
    }
    if !feature_flags.is_empty() {
        feature_flags.sort();
        mapped.warnings.push(format!(
            "TypeScript feature flags are not imported (no equivalent registry): {}",
            feature_flags.join(", ")
        ));
    }
    if !mapped.managed_alias_names.is_empty() && !mapped.model_aliases.is_empty() {
        let managed = mapped
            .model_aliases
            .keys()
            .filter(|alias| mapped.managed_alias_names.contains(*alias))
            .count();
        if managed > 0 {
            mapped.warnings.push(format!(
                "{managed} of the imported model aliases were sync-generated in TypeScript; \
                 they import too, since clients may already call them"
            ));
        }
    }
    if !transient.is_empty() {
        let mut parts: Vec<String> = transient
            .iter()
            .map(|(ns, n)| format!("{ns} ({n})"))
            .collect();
        parts.sort();
        mapped.warnings.push(format!(
            "runtime caches not imported (they rebuild from live traffic and discovery): {}",
            parts.join(", ")
        ));
    }
    if !never_import.is_empty() {
        let mut parts: Vec<String> = never_import
            .iter()
            .map(|(ns, n)| format!("{ns} ({n})"))
            .collect();
        parts.sort();
        mapped.warnings.push(format!(
            "host identity and secret namespaces are never imported: {}",
            parts.join(", ")
        ));
    }
    if !other_namespaces.is_empty() {
        let mut parts: Vec<String> = other_namespaces
            .iter()
            .map(|(ns, n)| format!("{ns} ({n})"))
            .collect();
        parts.sort();
        mapped.warnings.push(format!(
            "key_value namespaces with no equivalent in this gateway: {}",
            parts.join(", ")
        ));
    }
}

fn apply_settings_patch(
    settings: &mut Settings,
    patch: &[(String, Value)],
    warnings: &mut Vec<String>,
) {
    let as_u64 = |v: &Value| -> Option<u64> {
        v.as_u64()
            .or_else(|| v.as_f64().map(|f| f as u64))
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
    };
    let as_bool = |v: &Value| -> Option<bool> {
        v.as_bool().or_else(|| match v.as_str() {
            Some("true") | Some("1") => Some(true),
            Some("false") | Some("0") => Some(false),
            _ => None,
        })
    };
    for (key, value) in patch {
        match key.as_str() {
            "defaultStrategy" | "comboStrategy" | "defaultComboStrategy" => {
                if let Some(strategy) = value.as_str() {
                    let strategy = strategy.to_ascii_lowercase().replace('_', "-");
                    if let Some(canonical) =
                        crate::router::combo::try_normalize_strategy(&strategy)
                    {
                        if canonical != strategy {
                            warnings.push(format!(
                                "settings {key}: legacy strategy \"{strategy}\" migrated to \"{canonical}\""
                            ));
                        }
                        settings.proxy_defaults.default_strategy = canonical.to_string();
                        settings.mark_group_live("proxy_defaults");
                    } else {
                        warnings.push(format!(
                            "settings {key}: unknown strategy \"{strategy}\" not imported"
                        ));
                    }
                }
            }
            "stickySessionWindowSeconds" => {
                if let Some(secs) = as_u64(value).filter(|s| *s <= 86_400) {
                    settings.proxy_defaults.sticky_session_window_seconds = secs;
                    settings.mark_group_live("proxy_defaults");
                }
            }
            "sessionAffinityTtlMs" => {
                if let Some(ms) = as_u64(value) {
                    settings.selection.affinity_ttl_seconds = ms / 1000;
                }
            }
            "egressProxyUrl" => {
                if let Some(url) = value.as_str().filter(|s| !s.trim().is_empty()) {
                    if ["http://", "https://", "socks5://", "socks5h://"]
                        .iter()
                        .any(|scheme| url.starts_with(scheme))
                    {
                        settings.proxy_defaults.egress_proxy_url = Some(url.to_string());
                        settings.mark_group_live("proxy_defaults");
                    }
                }
            }
            "theme" => {
                if let Some(theme) = value
                    .as_str()
                    .filter(|t| ["light", "dark", "system"].contains(t))
                {
                    settings.ui.theme = theme.to_string();
                }
            }
            "locale" | "language" => {
                if let Some(locale) = value.as_str() {
                    // English-only: an imported zh/en preference
                    // lands as en; anything else leaves the default.
                    let locale = locale.split(['-', '_']).next().unwrap_or("");
                    if ["en", "zh"].contains(&locale) {
                        settings.ui.locale = "en".to_string();
                    }
                }
            }
            "defaultCombo" => {
                settings.ui.default_combo = value
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            "logPageSize" => {
                if let Some(n) = as_u64(value).filter(|n| (10..=500).contains(n)) {
                    settings.ui.log_page_size = n as u32;
                }
            }
            "compressionEnabled" => {
                if let Some(enabled) = as_bool(value) {
                    settings.compression_defaults.enabled = enabled;
                    settings.mark_group_live("compression_defaults");
                }
            }
            "compressionDefaultMode" | "defaultCompressionMode" => {
                if let Some(mode) = value.as_str() {
                    if crate::compression::CompressionMode::parse(mode).is_some() {
                        settings.compression_defaults.default_mode = mode.to_string();
                        settings.mark_group_live("compression_defaults");
                    }
                }
            }
            "requestTimeoutMs" => {
                if let Some(ms) = as_u64(value).filter(|m| (1_000..=3_600_000).contains(m)) {
                    settings.provider_defaults.request_timeout_ms = ms;
                    settings.mark_group_live("provider_defaults");
                }
            }
            "connectTimeoutMs" => {
                if let Some(ms) = as_u64(value).filter(|m| (1_000..=600_000).contains(m)) {
                    settings.provider_defaults.connect_timeout_ms = ms;
                    settings.mark_group_live("provider_defaults");
                }
            }
            "streamIdleTimeoutMs" => {
                if let Some(ms) = as_u64(value).filter(|m| (1_000..=3_600_000).contains(m)) {
                    settings.provider_defaults.stream_idle_timeout_ms = ms;
                    settings.mark_group_live("provider_defaults");
                }
            }
            "heartbeatMs" | "sseHeartbeatIntervalMs" => {
                if let Some(ms) = as_u64(value).filter(|m| (1_000..=300_000).contains(m)) {
                    settings.provider_defaults.heartbeat_ms = ms;
                    settings.mark_group_live("provider_defaults");
                }
            }
            "logRetentionDays" | "maxLogAgeDays" => {
                if let Some(days) = as_u64(value).filter(|d| (1..=365).contains(d)) {
                    settings.log_retention.max_age_days = days as u32;
                    settings.mark_group_live("log_retention");
                }
            }
            "ringBufferSize" => {
                if let Some(n) = as_u64(value).filter(|n| (100..=1_000_000).contains(n)) {
                    settings.log_retention.max_entries = n as u32;
                    settings.mark_group_live("log_retention");
                }
            }
            "promptCacheEnabled" => {
                if let Some(enabled) = as_bool(value) {
                    settings.prompt_cache.cache_system_prompts = enabled;
                    settings.prompt_cache.preserve_system_prompt = enabled;
                    settings.mark_group_live("prompt_cache");
                }
            }
            "promptCacheStrategy" => {
                // TS strategies pick how aggressively cache breakpoints are
                // placed; the fork's equivalent toggles are system-prompt
                // pinning and tool-definition stability.
                match value.as_str().map(|v| v.to_ascii_lowercase()).as_deref() {
                    Some("off" | "none" | "disabled") => {
                        settings.prompt_cache.cache_system_prompts = false;
                        settings.prompt_cache.cache_tool_definitions = false;
                        settings.mark_group_live("prompt_cache");
                    }
                    Some("system" | "system-only" | "conservative") => {
                        settings.prompt_cache.cache_system_prompts = true;
                        settings.prompt_cache.cache_tool_definitions = false;
                        settings.mark_group_live("prompt_cache");
                    }
                    Some("aggressive" | "full" | "all") => {
                        settings.prompt_cache.cache_system_prompts = true;
                        settings.prompt_cache.cache_tool_definitions = true;
                        settings.mark_group_live("prompt_cache");
                    }
                    Some(other) => warnings.push(format!(
                        "settings {key}: unknown strategy \"{other}\" not imported"
                    )),
                    None => {}
                }
            }
            "maxLogEntries" => {
                if let Some(n) = as_u64(value).filter(|n| (100..=1_000_000).contains(n)) {
                    settings.log_retention.max_entries = n as u32;
                    settings.mark_group_live("log_retention");
                }
            }
            _ => {}
        }
    }
}

// ── import ──────────────────────────────────────────────────────────────────

/// Absent document is `Ok(None)`; a present-but-corrupt one is an error.
/// Treating corrupt as empty would let a merge overwrite live credentials.
fn read_doc<T: serde::de::DeserializeOwned>(
    data_dir: &Path,
    name: &str,
) -> Result<Option<T>, ImportError> {
    let text = match crate::read_regular_file_to_string(&data_dir.join(name)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(ImportError::bad(format!(
                "existing {name} could not be read ({e}); fix or remove it before importing"
            )))
        }
    };
    serde_json::from_str(&text).map(Some).map_err(|e| {
        ImportError::bad(format!(
            "existing {name} is corrupt ({e}); fix or remove it before importing —              refusing to overwrite it"
        ))
    })
}

fn backup_file(name: &str, text: String) -> BackupFile {
    BackupFile {
        name: name.to_string(),
        json: Some(text),
        present: true,
    }
}

fn to_json<T: Serialize>(value: &T) -> Result<String, ImportError> {
    serde_json::to_string_pretty(value)
        .map_err(|e| ImportError::bad(format!("could not serialise import: {e}")))
}

/// Preview (`dry_run`) or apply a TS `storage.sqlite` import.
///
/// `secrets` are candidate `STORAGE_ENCRYPTION_KEY` values (direct key
/// and/or extracted from an uploaded env file); they are used in memory
/// only. Apply writes through `backup::restore`, so validation happens
/// before any write and a mid-write failure rolls back every document.
pub fn import_sqlite(
    data_dir: &Path,
    bytes: &[u8],
    secrets: &[String],
    mode: ImportMode,
    dry_run: bool,
    allow_without_credentials: bool,
) -> Result<ImportReport, ImportError> {
    let wal = bytes.get(18) == Some(&2) || bytes.get(19) == Some(&2);
    let conn = open_database(bytes)?;
    import_from_conn(
        data_dir,
        &conn,
        wal,
        secrets,
        mode,
        dry_run,
        allow_without_credentials,
        None,
    )
}

/// Selective variant of [`import_sqlite`]: only `categories` import.
pub fn import_sqlite_selected(
    data_dir: &Path,
    bytes: &[u8],
    secrets: &[String],
    mode: ImportMode,
    dry_run: bool,
    allow_without_credentials: bool,
    categories: Option<&HashSet<ImportCategory>>,
) -> Result<ImportReport, ImportError> {
    let wal = bytes.get(18) == Some(&2) || bytes.get(19) == Some(&2);
    let conn = open_database(bytes)?;
    import_from_conn(
        data_dir,
        &conn,
        wal,
        secrets,
        mode,
        dry_run,
        allow_without_credentials,
        categories,
    )
}

/// Path variant for streamed uploads: the file is never loaded into memory.
pub fn import_sqlite_path(
    data_dir: &Path,
    path: &Path,
    secrets: &[String],
    mode: ImportMode,
    dry_run: bool,
    allow_without_credentials: bool,
) -> Result<ImportReport, ImportError> {
    let (conn, wal) = open_database_path(path)?;
    import_from_conn(
        data_dir,
        &conn,
        wal,
        secrets,
        mode,
        dry_run,
        allow_without_credentials,
        None,
    )
}

/// Selective path variant of [`import_sqlite_path`].
pub fn import_sqlite_path_selected(
    data_dir: &Path,
    path: &Path,
    secrets: &[String],
    mode: ImportMode,
    dry_run: bool,
    allow_without_credentials: bool,
    categories: Option<&HashSet<ImportCategory>>,
) -> Result<ImportReport, ImportError> {
    let (conn, wal) = open_database_path(path)?;
    import_from_conn(
        data_dir,
        &conn,
        wal,
        secrets,
        mode,
        dry_run,
        allow_without_credentials,
        categories,
    )
}

fn import_from_conn(
    data_dir: &Path,
    conn: &rusqlite::Connection,
    wal: bool,
    secrets: &[String],
    mode: ImportMode,
    dry_run: bool,
    allow_without_credentials: bool,
    categories: Option<&HashSet<ImportCategory>>,
) -> Result<ImportReport, ImportError> {
    let mut connections = table_rows(conn, "provider_connections")?;
    let mut nodes = table_rows(conn, "provider_nodes")?;
    let mut combos = table_rows(conn, "combos")?;
    let mut api_keys = table_rows(conn, "api_keys")?;
    let mut key_value = table_rows(conn, "key_value")?;
    let mut proxy_rows = table_rows(conn, "proxy_registry")?;
    let assignment_rows = table_rows(conn, "proxy_assignments")?;
    if connections.is_none()
        && combos.is_none()
        && api_keys.is_none()
        && key_value.is_none()
        && proxy_rows.is_none()
        && !table_exists(conn, "usage_history")
        && !table_exists(conn, "call_logs")
    {
        return Err(ImportError::bad(
            "no OmniRoute tables found (provider_connections/combos/api_keys/key_value/proxy_registry/usage_history); \
             is this the TypeScript gateway's storage.sqlite?",
        ));
    }

    set_progress(dry_run, "reading", 0, 0);
    let mut decryptor = Decryptor::new(secrets);
    let mut mapped = Mapped {
        connections: Vec::new(),
        extras: HashMap::new(),
        prefixes: BTreeMap::new(),
        combos: Vec::new(),
        api_keys: Vec::new(),
        settings_patch: Vec::new(),
        system_prompt: None,
        proxies: Vec::new(),
        provider_proxies: BTreeMap::new(),
        global_egress: None,
        account_proxies: Vec::new(),
        account_proxy_pins: Vec::new(),
        proxy_enabled_global: true,
        connection_proxy_disabled: HashSet::new(),
        model_aliases: BTreeMap::new(),
        managed_alias_names: HashSet::new(),
        model_fanouts: Vec::new(),
        capability_overrides: Vec::new(),
        compression_patch: Vec::new(),
        legacy_proxies: Vec::new(),
        legacy_provider_proxies: BTreeMap::new(),
        usage: Vec::new(),
        usage_source: None,
        counts: TableCounts {
            provider_connections: connections.as_ref().map_or(0, Vec::len),
            provider_nodes: nodes.as_ref().map_or(0, Vec::len),
            combos: combos.as_ref().map_or(0, Vec::len),
            api_keys: api_keys.as_ref().map_or(0, Vec::len),
            settings: 0,
            usage_history: 0,
            proxies: proxy_rows.as_ref().map_or(0, Vec::len),
            proxy_assignments: assignment_rows.as_ref().map_or(0, Vec::len),
            model_aliases: 0,
            custom_models: 0,
        },
        imported: TableCounts::default(),
        skipped: Vec::new(),
        skipped_total: 0,
        warnings: Vec::new(),
    };
    // Header bytes 18/19 = file format write/read version; 2 means WAL.
    // An uploaded main file without its -wal sidecar can be missing the
    // newest rows, which is worth saying out loud.
    if wal {
        mapped.warnings.push(
            "database is in WAL mode: if the TypeScript gateway was running when this file \
             was copied, the newest rows may live in storage.sqlite-wal and not be in this upload"
                .to_string(),
        );
    }

    // Unknown tables are reported, never silently ignored: a newer TS
    // schema may carry state this importer does not map.
    {
        const KNOWN: &[&str] = &[
            "provider_connections", "provider_nodes", "combos", "api_keys",
            "key_value", "proxy_registry", "proxy_assignments",
            "usage_history", "call_logs", "sqlite_sequence",
        ];
        if let Ok(mut stmt) = conn.prepare(
            "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name LIMIT 200",
        ) {
            if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
                let unknown: Vec<String> = rows
                    .filter_map(Result::ok)
                    .filter(|n| !KNOWN.contains(&n.as_str()))
                    .map(|n| crate::sanitize_log_field(&n))
                    .collect();
                if !unknown.is_empty() {
                    mapped.warnings.push(format!(
                        "tables not imported (unknown to this importer): {}",
                        unknown.join(", ")
                    ));
                }
            }
        }
        let user_version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0);
        if user_version != 0 {
            mapped.warnings.push(format!(
                "database user_version={user_version}; column mapping is by name, verify the preview counts"
            ));
        }
    }

    decryptor.current_kind = "provider_nodes";
    let node_map = match &nodes {
        Some(rows) => map_nodes(&mut decryptor, rows, &mut mapped),
        None => HashMap::new(),
    };
    decryptor.current_kind = "provider_connections";
    if let Some(rows) = &connections {
        map_connections(&mut decryptor, rows, &node_map, &mut mapped);
    }
    // Combo steps may name the node id or its model prefix.
    let mut remap: HashMap<String, String> = HashMap::new();
    for (node_id, node) in &node_map {
        remap.insert(node_id.clone(), node.provider_id.clone());
        if let Some(prefix) = &node.prefix {
            remap.insert(
                prefix.trim().trim_end_matches('/').to_string(),
                node.provider_id.clone(),
            );
        }
    }
    if let Some(rows) = &combos {
        map_combos(rows, &remap, &mut mapped);
    }
    decryptor.current_kind = "api_keys";
    if let Some(rows) = &api_keys {
        map_api_keys(&mut decryptor, rows, &mut mapped);
    }
    if let Some(rows) = &key_value {
        decryptor.current_kind = "key_value";
        map_settings(&mut decryptor, rows, &remap, &mut mapped);
    }
    // Proxies after settings: `proxyEnabled` decides assignment activation,
    // and a global assignment overrides the legacy `egressProxyUrl` key.
    decryptor.current_kind = "proxies";
    let imported_proxies = match &proxy_rows {
        Some(rows) => map_proxies(&mut decryptor, rows, &mut mapped),
        None => HashMap::new(),
    };
    if !mapped.connection_proxy_disabled.is_empty() {
        mapped.warnings.push(format!(
            "{} connection(s) have proxying disabled in TypeScript (proxy_enabled=0); \
             their proxy fields were not imported",
            mapped.connection_proxy_disabled.len()
        ));
    }
    set_progress(dry_run, "mapping_usage", 0, mapped.counts.usage_history);
    map_usage(conn, &node_map, &mut mapped)?;

    // Existing state, for an honest preview: what is here now, what a
    // replace would delete, and the created/updated split of a merge.
    let existing_connections: Vec<ProviderConnection> =
        read_doc(data_dir, "provider-connections.json")?.unwrap_or_default();
    let existing_combos: Vec<ManagedCombo> = read_doc(data_dir, "combos.json")?.unwrap_or_default();
    let existing_keys: Vec<ApiKeyEntry> = read_doc(data_dir, "api-keys.json")?.unwrap_or_default();
    let existing_proxy_store: ProxyStoreFile =
        read_doc(data_dir, "proxies.json")?.unwrap_or_default();
    let existing_settings: Option<Settings> = read_doc(data_dir, "settings.json")?;
    let existing_aliases: BTreeMap<String, String> =
        read_doc(data_dir, "model-aliases.json")?.unwrap_or_default();
    if mode == ImportMode::Merge {
        for conn in mapped.connections.iter_mut() {
            if conn.allow_internal == Some(false) {
                if let Some(existing) = existing_connections.iter().find(|c| {
                    c.id == conn.id
                        && c.provider == conn.provider
                        && c.base_url == conn.base_url
                        && c.allow_internal_effective()
                }) {
                    conn.allow_internal = Some(true);
                    conn.allow_internal_inferred = existing.allow_internal_inferred;
                    conn.enabled = existing.enabled;
                }
            }
        }
    }
    let settings_doc_exists = existing_settings.is_some();
    // Assignments resolve against imported proxies first, then the pool
    // already here (an assignments-only database can still bind them).
    if let Some(rows) = &assignment_rows {
        let existing_pool: HashMap<String, Proxy> = existing_proxy_store
            .proxies
            .iter()
            .map(|p| (p.id.clone(), p.clone()))
            .collect();
        let mut valid_connection_ids: HashSet<String> =
            mapped.connections.iter().map(|c| c.id.clone()).collect();
        if mode == ImportMode::Merge
            || connections.is_none()
            || categories.is_some_and(|c| !c.contains(&ImportCategory::Accounts))
        {
            valid_connection_ids.extend(existing_connections.iter().map(|c| c.id.clone()));
        }
        map_proxy_assignments(
            rows,
            &imported_proxies,
            &existing_pool,
            &remap,
            &valid_connection_ids,
            &mut mapped,
        );
    }
    let usage_keys: Vec<String> = mapped
        .usage
        .iter()
        .filter_map(|r| r.source_key.clone())
        .collect();
    let (existing_usage, usage_duplicates) =
        crate::history::history_import_preview(data_dir, &usage_keys).map_err(|e| ImportError {
            status: 500,
            message: e,
            code: Some("history_unavailable".to_string()),
            report: None,
        })?;
    if mapped.usage_source.is_some() && !mapped.usage.is_empty() {
        mapped.warnings.push(
            "imported usage rows are exempt from history retention pruning,              so restored stats older than the retention window survive restarts"
                .to_string(),
        );
        if mode == ImportMode::Merge && usage_duplicates > 0 {
            mapped.warnings.push(format!(
                "{usage_duplicates} usage row(s) already imported from this                  backup; merge skips them instead of double-counting"
            ));
        }
    }
    // Selective import: drop unselected categories before counts,
    // credential blocking, and replace semantics are computed, so a
    // category the operator unchecked cannot block, delete, or write.
    let category_infos = prune_unselected(&mut mapped, categories);
    if let Some(selection) = categories {
        let has = |c: ImportCategory| selection.contains(&c);
        if !has(ImportCategory::Accounts) {
            connections = None;
            nodes = None;
        }
        if !has(ImportCategory::Combos) {
            combos = None;
        }
        if !has(ImportCategory::ApiKeys) {
            api_keys = None;
        }
        if !has(ImportCategory::Proxies) {
            proxy_rows = None;
        }
        if !has(ImportCategory::Settings)
            && !has(ImportCategory::Aliases)
            && !has(ImportCategory::Models)
            && !has(ImportCategory::Compression)
        {
            key_value = None;
        }
    }
    // Only selected categories can block on undecryptable credentials.
    let credentials = decryptor.counts.clone();
    let undecryptable_selected: usize = decryptor
        .by_kind
        .iter()
        .filter(|(kind, _)| match kind.as_str() {
            "provider_connections" | "provider_nodes" => {
                categories.is_none_or(|c| c.contains(&ImportCategory::Accounts))
            }
            "api_keys" => categories.is_none_or(|c| c.contains(&ImportCategory::ApiKeys)),
            "proxies" | "key_value" => {
                categories.is_none_or(|c| c.contains(&ImportCategory::Proxies))
            }
            _ => true,
        })
        .map(|(_, counts)| counts.undecryptable_fields)
        .sum();
    let blocked = undecryptable_selected > 0;
    let block_reason = blocked.then(|| {
        if decryptor.has_key() {
            format!(
                "{} credential field(s) could not be decrypted with the supplied \
                 STORAGE_ENCRYPTION_KEY. Check it matches the TypeScript install \
                 (server.env/.env next to storage.sqlite), or explicitly import without credentials.",
                undecryptable_selected
            )
        } else {
            format!(
                "{} credential field(s) are encrypted (enc:v1) and no STORAGE_ENCRYPTION_KEY \
                 was supplied. Upload server.env/.env or paste the key, or explicitly \
                 import without credentials.",
                undecryptable_selected
            )
        }
    });

    let block_code = blocked.then(|| {
        if credentials.legacy_fields > 0
            && credentials.legacy_fields == undecryptable_selected
        {
            "undecryptable_legacy".to_string()
        } else if decryptor.has_key() {
            "wrong_key".to_string()
        } else {
            "missing_key".to_string()
        }
    });

    let existing_counts = TableCounts {
        provider_connections: existing_connections.len(),
        provider_nodes: existing_connections
            .iter()
            .map(|c| c.provider.as_str())
            .collect::<HashSet<_>>()
            .len(),
        combos: existing_combos.len(),
        api_keys: existing_keys.len(),
        settings: usize::from(settings_doc_exists),
        usage_history: existing_usage,
        proxies: existing_proxy_store.proxies.len(),
        proxy_assignments: existing_proxy_store.provider_proxies.len()
            + existing_proxy_store.account_proxies.len(),
        model_aliases: existing_aliases.len(),
        custom_models: 0,
    };
    let (will_delete, imported_created, imported_updated) = match mode {
        ImportMode::Replace => (
            TableCounts {
                provider_connections: if connections.is_some() {
                    existing_counts.provider_connections
                } else {
                    0
                },
                provider_nodes: 0,
                combos: if combos.is_some() {
                    existing_counts.combos
                } else {
                    0
                },
                api_keys: if api_keys.is_some() {
                    existing_counts.api_keys
                } else {
                    0
                },
                settings: if mapped.settings_patch.is_empty() {
                    0
                } else {
                    existing_counts.settings
                },
                usage_history: if mapped.usage_source.is_some() {
                    existing_counts.usage_history
                } else {
                    0
                },
                proxies: if proxy_rows.is_some() {
                    existing_counts.proxies
                } else {
                    0
                },
                proxy_assignments: if proxy_rows.is_some() {
                    existing_counts.proxy_assignments
                } else {
                    0
                },
                model_aliases: if key_value.is_some()
                    && categories.is_none_or(|c| c.contains(&ImportCategory::Aliases))
                {
                    existing_counts.model_aliases
                } else {
                    0
                },
                custom_models: 0,
            },
            mapped.imported.clone(),
            TableCounts::default(),
        ),
        ImportMode::Merge => {
            let conn_updated = mapped
                .connections
                .iter()
                .filter(|c| existing_connections.iter().any(|e| e.id == c.id))
                .count();
            let combo_updated = mapped
                .combos
                .iter()
                .filter(|c| existing_combos.iter().any(|e| e.name == c.name))
                .count();
            let key_updated = mapped
                .api_keys
                .iter()
                .filter(|k| existing_keys.iter().any(|e| e.id == k.id || e.key == k.key))
                .count();
            // A proxy already here under the same id, or the same exit
            // (kind+url+username) under a hand-made id, is an update —
            // re-importing the same backup creates nothing twice.
            let proxy_updated = mapped
                .proxies
                .iter()
                .filter(|p| {
                    existing_proxy_store.proxies.iter().any(|e| {
                        e.id == p.id
                            || (e.kind == p.kind && e.url == p.url && e.username == p.username)
                    })
                })
                .count();
            let assignment_updated = mapped
                .provider_proxies
                .keys()
                .filter(|provider| {
                    existing_proxy_store
                        .provider_proxies
                        .contains_key(*provider)
                })
                .count()
                + usize::from(
                    matches!(mapped.global_egress, Some(GlobalEgress::Url(_)))
                        && existing_settings
                            .as_ref()
                            .is_some_and(|s| s.proxy_defaults.egress_proxy_url.is_some()),
                )
                + usize::from(
                    matches!(mapped.global_egress, Some(GlobalEgress::Chain(_)))
                        && existing_proxy_store.upstream.proxy_id.is_some(),
                )
                + mapped
                    .account_proxy_pins
                    .iter()
                    .filter(|(conn_id, _)| {
                        existing_proxy_store.account_proxies.contains_key(conn_id)
                    })
                    .count()
                + mapped
                    .account_proxies
                    .iter()
                    .filter(|(conn_id, _)| {
                        existing_connections
                            .iter()
                            .chain(mapped.connections.iter())
                            .any(|c| &c.id == conn_id && c.proxy_url.is_some())
                    })
                    .count();
            let updated = TableCounts {
                provider_connections: conn_updated,
                provider_nodes: 0,
                combos: combo_updated,
                api_keys: key_updated,
                settings: if settings_doc_exists {
                    mapped.imported.settings
                } else {
                    0
                },
                usage_history: usage_duplicates,
                proxies: proxy_updated,
                proxy_assignments: assignment_updated,
                model_aliases: mapped
                    .model_aliases
                    .keys()
                    .filter(|alias| existing_aliases.contains_key(*alias))
                    .count(),
                custom_models: 0,
            };
            let created = TableCounts {
                provider_connections: mapped.imported.provider_connections - conn_updated,
                provider_nodes: mapped.imported.provider_nodes,
                combos: mapped.imported.combos - combo_updated,
                api_keys: mapped.imported.api_keys - key_updated,
                settings: mapped.imported.settings - updated.settings,
                usage_history: mapped.imported.usage_history - usage_duplicates,
                proxies: mapped.imported.proxies - proxy_updated,
                proxy_assignments: mapped.imported.proxy_assignments - assignment_updated,
                model_aliases: mapped.imported.model_aliases - updated.model_aliases,
                custom_models: mapped.imported.custom_models,
            };
            (TableCounts::default(), created, updated)
        }
    };
    let mut settings_keys: Vec<String> = Vec::new();
    for (key, _) in &mapped.settings_patch {
        if !settings_keys.contains(key) {
            settings_keys.push(key.clone());
        }
    }

    if mode == ImportMode::Merge {
        mapped.imported.usage_history -= usage_duplicates;
    }
    let mut report = ImportReport {
        ok: true,
        dry_run,
        mode: mode.as_str().to_string(),
        restart_required: !dry_run,
        counts: mapped.counts.clone(),
        imported: mapped.imported.clone(),
        credentials,
        skipped: mapped.skipped.clone(),
        skipped_total: mapped.skipped_total,
        warnings: group_warnings(&mapped.warnings),
        blocked,
        block_reason: block_reason.clone(),
        block_code,
        max_upload_bytes: MAX_SQLITE_BYTES,
        existing_counts,
        will_delete,
        imported_created,
        imported_updated,
        credentials_by_kind: decryptor.by_kind.clone(),
        settings_keys,
        written: Vec::new(),
        categories: category_infos.clone(),
        selected_categories: category_infos
            .iter()
            .filter(|c| c.selected)
            .map(|c| c.name.clone())
            .collect(),
    };

    if dry_run {
        set_progress(true, "done", mapped.usage.len(), mapped.usage.len());
        return Ok(report);
    }
    set_progress(false, "writing_config", 0, mapped.usage.len());
    if blocked && !allow_without_credentials {
        return Err(ImportError {
            status: 409,
            message: block_reason.unwrap_or_else(|| "credentials could not be decrypted".into()),
            code: report.block_code.clone(),
            report: Some(report),
        });
    }
    if blocked {
        report.warnings.push(
            "imported WITHOUT undecryptable credentials at the operator's explicit request; \
             affected connections/keys need their credentials re-entered"
                .to_string(),
        );
    }

    // ── merge / replace against the current documents ────────────────────
    let mut files: Vec<BackupFile> = Vec::new();

    if connections.is_some()
        || !mapped.account_proxies.is_empty()
        || !mapped.account_proxy_pins.is_empty()
        || !mapped.model_fanouts.is_empty()
    {
        // Replace only replaces kinds the database actually carries: an
        // assignments-only import must not wipe the connection document.
        let replace_connections = mode == ImportMode::Replace && connections.is_some();
        let mut merged: Vec<ProviderConnection> = if replace_connections {
            Vec::new()
        } else {
            read_doc(data_dir, "provider-connections.json")?.unwrap_or_default()
        };
        for mut connection in mapped.connections {
            if let Some(existing) = merged.iter_mut().find(|c| c.id == connection.id) {
                // Field-level credential merge: an import without
                // credentials (explicit allow-without, or a TS row that
                // never carried one) must not wipe the working secret
                // already stored here.
                let blank = |v: &Option<String>| {
                    v.as_deref().map(str::trim).unwrap_or_default().is_empty()
                };
                if blank(&connection.api_key) {
                    connection.api_key = existing.api_key.clone();
                }
                if blank(&connection.oauth.access_token) {
                    connection.oauth.access_token = existing.oauth.access_token.clone();
                }
                if blank(&connection.oauth.refresh_token) {
                    connection.oauth.refresh_token = existing.oauth.refresh_token.clone();
                }
                if blank(&connection.oauth.id_token) {
                    connection.oauth.id_token = existing.oauth.id_token.clone();
                }
                if connection.oauth.provider_specific_data.is_none() {
                    connection.oauth.provider_specific_data =
                        existing.oauth.provider_specific_data.clone();
                }
                if blank(&connection.proxy_url) {
                    connection.proxy_url = existing.proxy_url.clone();
                }
                if connection.priority.is_none() {
                    connection.priority = existing.priority;
                }
                *existing = connection;
            } else {
                merged.push(connection);
            }
        }
        // Account-scope assignments pin the connection's own proxy_url;
        // the registry assignment outranks a proxy_url on the TS row.
        // A relay pin outranks any proxy_url the TS row carried (the
        // assignment is the operator's explicit exit for this account);
        // clearing it also keeps the dashboard from showing a tunnel that
        // egress resolution would shadow. A later hand-edit sets a fresh
        // proxy_url, which then wins over the pin again.
        for (conn_id, _) in &mapped.account_proxy_pins {
            if let Some(conn) = merged.iter_mut().find(|c| &c.id == conn_id) {
                conn.proxy_url = None;
            }
        }
        for (conn_id, url) in &mapped.account_proxies {
            match merged.iter_mut().find(|c| &c.id == conn_id) {
                Some(conn) => conn.proxy_url = Some(url.clone()),
                None => report.warnings.push(format!(
                    "account proxy assignment for connection {conn_id} could not be applied (connection missing)"
                )),
            }
        }
        // key_value model namespaces fan out onto connections: custom
        // models join the operator model list, synced models seed the
        // discovery list, compat/custom hidden flags hide, and capability
        // hints merge into per-connection metadata (existing values win
        // per field — a live sync knows more than an old export).
        for fanout in &mapped.model_fanouts {
            let mut matched = 0usize;
            for conn in merged.iter_mut() {
                let hit = match &fanout.connection_id {
                    Some(id) => &conn.id == id,
                    None => conn.provider == fanout.provider,
                };
                if !hit {
                    continue;
                }
                matched += 1;
                for model in &fanout.models {
                    let list = if fanout.synced {
                        &mut conn.synced_models
                    } else {
                        &mut conn.model_list
                    };
                    if !list.contains(model) {
                        list.push(model.clone());
                    }
                }
                for model in &fanout.hidden {
                    if !conn.hidden_models.contains(model) {
                        conn.hidden_models.push(model.clone());
                    }
                }
                for (model, metadata) in &fanout.metadata {
                    let entry = conn.model_metadata.entry(model.clone()).or_default();
                    if entry.context_window.is_none() {
                        entry.context_window = metadata.context_window;
                    }
                    if entry.max_output_tokens.is_none() {
                        entry.max_output_tokens = metadata.max_output_tokens;
                    }
                    if entry.supports_vision.is_none() {
                        entry.supports_vision = metadata.supports_vision;
                    }
                    if entry.supports_tools.is_none() {
                        entry.supports_tools = metadata.supports_tools;
                    }
                    if entry.supports_reasoning.is_none() {
                        entry.supports_reasoning = metadata.supports_reasoning;
                    }
                }
            }
            if matched == 0 {
                report.warnings.push(format!(
                    "model list for provider {} matched no connection in this gateway; not imported",
                    fanout.provider
                ));
            }
        }
        files.push(backup_file("provider-connections.json", to_json(&merged)?));

        let mut extras: HashMap<String, ConnectionExtras> = if replace_connections {
            HashMap::new()
        } else {
            read_doc(data_dir, "provider-connection-extras.json")?.unwrap_or_default()
        };
        for (id, mut extra) in mapped.extras {
            if extra.headers.is_empty() {
                if let Some(existing) = extras.get(&id) {
                    extra.headers = existing.headers.clone();
                    if extra.timeout_ms.is_none() {
                        extra.timeout_ms = existing.timeout_ms;
                    }
                }
            }
            extras.insert(id, extra);
        }
        // Drop extras for connections that no longer exist (replace mode,
        // or a merge that overwrote ids) so stale header secrets do not
        // linger for deleted accounts.
        let live: HashSet<&str> = merged.iter().map(|c| c.id.as_str()).collect();
        extras.retain(|id, _| live.contains(id.as_str()));
        files.push(backup_file(
            "provider-connection-extras.json",
            to_json(&extras)?,
        ));
    }

    if nodes.is_some() && !mapped.prefixes.is_empty() {
        let mut prefixes: BTreeMap<String, String> = match mode {
            ImportMode::Merge => read_doc(data_dir, "provider-prefixes.json")?.unwrap_or_default(),
            ImportMode::Replace => BTreeMap::new(),
        };
        for (provider, prefix) in mapped.prefixes {
            // A prefix claimed by another provider loses to the incumbent
            // in merge mode; the import must not fail whole-sale over it.
            if prefixes
                .iter()
                .any(|(p, claimed)| claimed == &prefix && p != &provider)
            {
                report.warnings.push(format!(
                    "provider {provider}: prefix \"{prefix}\" already claimed here; kept the existing claim"
                ));
                continue;
            }
            prefixes.insert(provider, prefix);
        }
        files.push(backup_file("provider-prefixes.json", to_json(&prefixes)?));
    }

    if combos.is_some() {
        let mut merged: Vec<ManagedCombo> = match mode {
            ImportMode::Merge => read_doc(data_dir, "combos.json")?.unwrap_or_default(),
            ImportMode::Replace => Vec::new(),
        };
        for mut combo in mapped.combos {
            if let Some(existing) = merged.iter_mut().find(|c| c.name == combo.name) {
                combo.id = existing.id.clone();
                *existing = combo;
            } else if merged.iter().any(|c| c.id == combo.id) {
                combo.id = format!("combo_{}", crate::server::security::random_id(8));
                merged.push(combo);
            } else {
                merged.push(combo);
            }
        }
        files.push(backup_file("combos.json", to_json(&merged)?));
    }

    if api_keys.is_some() {
        let mut merged: Vec<ApiKeyEntry> = match mode {
            ImportMode::Merge => read_doc(data_dir, "api-keys.json")?.unwrap_or_default(),
            ImportMode::Replace => Vec::new(),
        };
        for mut entry in mapped.api_keys {
            if let Some(existing) = merged
                .iter_mut()
                .find(|k| k.id == entry.id || k.key == entry.key)
            {
                // Re-import must not reset spend: counters only move
                // forward, and the local id/creation stamp survive.
                entry.id = existing.id.clone();
                entry.cost_usd = entry.cost_usd.max(existing.cost_usd);
                entry.daily_spent_usd = entry.daily_spent_usd.max(existing.daily_spent_usd);
                entry.weekly_spent_usd = entry.weekly_spent_usd.max(existing.weekly_spent_usd);
                entry.total_requests = entry.total_requests.max(existing.total_requests);
                if entry.created_at_ms == 0 {
                    entry.created_at_ms = existing.created_at_ms;
                }
                *existing = entry;
            } else {
                merged.push(entry);
            }
        }
        files.push(backup_file("api-keys.json", to_json(&merged)?));
    }

    // Proxy pool + provider assignments + chain. Replace resets the whole
    // store when the registry table is present; merge upserts by id, with
    // a same-exit record under a hand-made id updated in place instead of
    // duplicated (assignments then point at the surviving id).
    if proxy_rows.is_some()
        || !mapped.proxy_enabled_global
        || !mapped.provider_proxies.is_empty()
        || !mapped.account_proxy_pins.is_empty()
        || !mapped.legacy_proxies.is_empty()
        || matches!(mapped.global_egress, Some(GlobalEgress::Chain(_)))
    {
        let mut store: ProxyStoreFile = match mode {
            ImportMode::Merge => existing_proxy_store.clone(),
            ImportMode::Replace if proxy_rows.is_some() => ProxyStoreFile::default(),
            ImportMode::Replace => existing_proxy_store.clone(),
        };
        let mut id_remap: HashMap<String, String> = HashMap::new();
        // Records whose exit changed under an existing id: their probe
        // metadata describes the old exit and must go with the verdict.
        let mut reset_probe_ids: Vec<String> = Vec::new();
        for mut proxy in mapped.proxies.into_iter().chain(mapped.legacy_proxies) {
            // Credentials are part of the exit identity: a same-origin
            // relay carrying a *different* token is a different exit, not
            // an update to the record already here. A credential missing
            // on either side is compatible — the merge fills it in (or
            // preserves the stored one, below).
            let credential_compatible = |stored: &Option<String>, imported: &Option<String>| {
                stored.is_none() || imported.is_none() || stored == imported
            };
            let position = store
                .proxies
                .iter()
                .position(|e| {
                    e.id != proxy.id
                        && e.kind == proxy.kind
                        && e.url == proxy.url
                        && e.username == proxy.username
                        && credential_compatible(&e.password, &proxy.password)
                        && credential_compatible(&e.relay_token, &proxy.relay_token)
                })
                .or_else(|| store.proxies.iter().position(|e| e.id == proxy.id));
            let Some(position) = position else {
                store.proxies.push(proxy);
                continue;
            };
            let existing = store.proxies[position].clone();
            if existing.id != proxy.id {
                id_remap.insert(proxy.id.clone(), existing.id.clone());
                proxy.id = existing.id.clone();
            }
            // An import that could not decrypt a credential (explicit
            // allow-without-credentials) must not wipe the working
            // one already stored here — that turned a re-import into
            // a relay that only answers 401.
            if proxy.relay_token.is_none() {
                proxy.relay_token = existing.relay_token.clone();
            }
            if proxy.password.is_none() {
                proxy.password = existing.password.clone();
            }
            if proxy.username.is_none() {
                proxy.username = existing.username.clone();
            }
            // A probe verdict describes the exit that was dialled. The
            // imported record carries no verdict of its own, so an
            // unchanged exit keeps the stored one whole — success
            // *and* failure (copying only `last_ok_ms` cleared a known
            // failure and resurrected a dead exit as Alive) — while a
            // changed exit (new host/kind/credential, including a
            // credential the stored record lacked) resets to untested
            // instead of inheriting the old exit's Alive verdict and
            // being distributed on it.
            let exit_changed = existing.kind != proxy.kind
                || existing.url != proxy.url
                || existing.username != proxy.username
                || existing.password != proxy.password
                || existing.relay_token != proxy.relay_token;
            if exit_changed {
                proxy.last_ok_ms = None;
                proxy.last_error = None;
                proxy.latency_ms = None;
                reset_probe_ids.push(proxy.id.clone());
            } else {
                proxy.last_ok_ms = existing.last_ok_ms;
                proxy.last_error = existing.last_error.clone();
                proxy.latency_ms = existing.latency_ms;
            }
            store.proxies[position] = proxy;
        }
        for id in &reset_probe_ids {
            store.probe_meta.remove(id);
        }
        let resolve_id = |id: &str| id_remap.get(id).cloned().unwrap_or_else(|| id.to_string());
        for (provider, proxy_id) in &mapped.provider_proxies {
            store
                .provider_proxies
                .insert(provider.clone(), resolve_id(proxy_id));
        }
        // Legacy proxyConfig assignments only fill scopes the registry
        // left unassigned; the registry is the newer store and wins.
        for (provider, proxy_id) in &mapped.legacy_provider_proxies {
            store
                .provider_proxies
                .entry(provider.clone())
                .or_insert_with(|| resolve_id(proxy_id));
        }
        for (conn_id, proxy_id) in &mapped.account_proxy_pins {
            store
                .account_proxies
                .insert(conn_id.clone(), resolve_id(proxy_id));
        }
        store.proxies_enabled = mapped.proxy_enabled_global;
        if let Some(GlobalEgress::Chain(proxy_id)) = &mapped.global_egress {
            store.upstream = UpstreamChain {
                enabled: mapped.proxy_enabled_global,
                proxy_id: Some(resolve_id(proxy_id)),
            };
        }
        // Assignments pointing at proxies the replace removed must not
        // linger as fail-closed traps.
        let live: HashSet<&str> = store.proxies.iter().map(|p| p.id.as_str()).collect();
        store
            .provider_proxies
            .retain(|_, proxy_id| live.contains(proxy_id.as_str()));
        store
            .account_proxies
            .retain(|_, proxy_id| live.contains(proxy_id.as_str()));
        if store
            .upstream
            .proxy_id
            .as_deref()
            .is_some_and(|id| !live.contains(id))
        {
            store.upstream = UpstreamChain::default();
        }
        files.push(backup_file("proxies.json", to_json(&store)?));
    }

    // Settings document: the key_value patch, plus the global proxy
    // assignment landing on the egress fallback. Replace with a registry
    // present but no global assignment clears a stale fallback, matching
    // the pool reset above.
    let egress_action = match &mapped.global_egress {
        Some(GlobalEgress::Url(url)) => Some(Some(url.clone())),
        _ if mode == ImportMode::Replace && proxy_rows.is_some() => Some(None),
        _ => None,
    };
    if !mapped.settings_patch.is_empty() || egress_action.is_some() {
        let mut settings: Settings = match mode {
            ImportMode::Merge => existing_settings.clone().unwrap_or_default(),
            ImportMode::Replace if !mapped.settings_patch.is_empty() => Settings::default(),
            ImportMode::Replace => existing_settings.clone().unwrap_or_default(),
        };
        apply_settings_patch(&mut settings, &mapped.settings_patch, &mut report.warnings);
        if let Some(action) = egress_action {
            if action.is_some()
                && mapped
                    .settings_patch
                    .iter()
                    .any(|(key, _)| key == "egressProxyUrl")
            {
                report.warnings.push(
                    "both a global proxy assignment and the legacy egressProxyUrl setting \
                     were present; the assignment wins"
                        .to_string(),
                );
            }
            if action.is_none() && settings.proxy_defaults.egress_proxy_url.is_some() {
                report.warnings.push(
                    "replace import cleared the previous default egress proxy \
                     (the database has no global proxy assignment)"
                        .to_string(),
                );
            }
            settings.proxy_defaults.egress_proxy_url = action;
            settings.mark_group_live("proxy_defaults");
        }
        settings.updated_at_ms = crate::server::security::now_ms();
        files.push(backup_file("settings.json", to_json(&settings)?));
    }

    if !mapped.model_aliases.is_empty()
        || (mode == ImportMode::Replace
            && key_value.is_some()
            && categories.is_none_or(|c| c.contains(&ImportCategory::Aliases)))
    {
        let mut aliases: BTreeMap<String, String> = match mode {
            ImportMode::Merge => existing_aliases.clone(),
            ImportMode::Replace => BTreeMap::new(),
        };
        for (alias, target) in &mapped.model_aliases {
            aliases.insert(alias.clone(), target.clone());
        }
        files.push(backup_file("model-aliases.json", to_json(&aliases)?));
    }

    if !mapped.capability_overrides.is_empty() {
        let mut rows: Vec<crate::server::capability_overrides::CapabilityOverride> = match mode {
            ImportMode::Merge => {
                read_doc(data_dir, "model-capability-overrides.json")?.unwrap_or_default()
            }
            ImportMode::Replace => Vec::new(),
        };
        for imported in mapped.capability_overrides {
            if let Some(existing) = rows
                .iter_mut()
                .find(|r| r.provider == imported.provider && r.model == imported.model)
            {
                if existing.capabilities.supports_vision.is_none() {
                    existing.capabilities.supports_vision = imported.capabilities.supports_vision;
                }
            } else {
                rows.push(imported);
            }
        }
        files.push(backup_file(
            "model-capability-overrides.json",
            to_json(&rows)?,
        ));
    }

    if let Some(prompt) = mapped.system_prompt {
        files.push(backup_file("custom-system-prompt.txt", prompt));
    }

    if files.is_empty() && mapped.usage_source.is_none() {
        return Err(ImportError::bad(
            "nothing importable found in this database",
        ));
    }

    if !files.is_empty() {
        let backup = Backup {
            format_version: backup::FORMAT_VERSION,
            mode: "full".to_string(),
            created_at_ms: crate::server::security::now_ms(),
            app_version: crate::VERSION_LONG.to_string(),
            files,
            history_db: None,
            complete: false,
            envelope_warnings: Vec::new(),
        };
        let restore = backup::restore(data_dir, &backup, false).map_err(|e| ImportError {
            status: 400,
            message: e,
            code: None,
            report: None,
        })?;
        report.written = restore.written;
    }

    // Compression namespace lands in omniroute.toml's [compression]
    // table (the dashboard compression page's document), merged over
    // whatever is already there in merge mode.
    if !mapped.compression_patch.is_empty() {
        let existing = if mode == ImportMode::Merge {
            let text = crate::read_regular_file_to_string(&data_dir.join("omniroute.toml"))
                .unwrap_or_default();
            let root: Option<toml::Value> = toml::from_str(&text).ok();
            let table = root
                .as_ref()
                .and_then(|r| r.get("compression"))
                .and_then(|c| serde_json::to_value(c).ok());
            crate::compression::CompressionConfig::from_toml_and_env(table.as_ref(), &|_| None)
        } else {
            crate::compression::CompressionConfig::default()
        };
        let mut table = serde_json::to_value(&existing).unwrap_or_else(|_| json!({}));
        if let Some(object) = table.as_object_mut() {
            for (key, value) in &mapped.compression_patch {
                object.insert(key.clone(), value.clone());
            }
        }
        let config =
            crate::compression::CompressionConfig::from_toml_and_env(Some(&table), &|_| None);
        crate::config::persist_compression_config(data_dir, &config).map_err(|e| ImportError {
            status: 500,
            message: format!(
                "config documents were written, but compression settings import failed ({e}); \
                     re-run the import to retry"
            ),
            code: Some("compression_import_failed".to_string()),
            report: None,
        })?;
        report.written.push("omniroute.toml".to_string());
    }

    // Usage lands after the config documents: if this fails, the report
    // says so and re-running the import retries only the usage rows
    // (config merge is idempotent, usage dedupes on source_key).
    if mapped.usage_source.is_some() {
        set_progress(false, "writing_usage", 0, mapped.usage.len());
        let (inserted, duplicates, _deleted) =
            crate::history::import_history_rows_progress(
                data_dir,
                &mapped.usage,
                mode == ImportMode::Replace,
                &mut |done, total| set_progress(false, "writing_usage", done, total),
            )
        .map_err(|e| ImportError {
            status: 500,
            message: format!(
                "config documents were written, but usage history import failed ({e}); \
                 re-run the import to retry the usage rows"
            ),
            code: Some("usage_import_failed".to_string()),
            report: None,
        })?;
        report.imported.usage_history = inserted;
        report.imported_created.usage_history = inserted;
        report.imported_updated.usage_history = duplicates;
        report.written.push(crate::history::DB_FILE.to_string());
    }
    set_progress(false, "done", mapped.usage.len(), mapped.usage.len());
    Ok(report)
}

#[cfg(test)]
mod sqlite_import_tests {
    use super::*;
    use aes_gcm::aead::{Aead, KeyInit};

    const SECRET: &str = "test-storage-secret-0123456789";

    /// Encrypt exactly like the TS gateway: scrypt(static salt) +
    /// AES-256-GCM with a 16-byte IV, `enc:v1:iv:ct:tag` hex.
    fn enc_v1(secret: &str, plaintext: &str) -> String {
        enc_v1_salt(secret, STATIC_SALT, plaintext)
    }

    fn enc_v1_salt(secret: &str, salt: &[u8], plaintext: &str) -> String {
        type Aes256Gcm16 = aes_gcm::AesGcm<aes_gcm::aes::Aes256, aes_gcm::aead::consts::U16>;
        // scrypt in a debug build is slow; the fixture reuses two keys.
        static CACHE: std::sync::Mutex<Option<std::collections::HashMap<Vec<u8>, [u8; 32]>>> =
            std::sync::Mutex::new(None);
        let key = {
            let mut cache = CACHE.lock().unwrap();
            let map = cache.get_or_insert_with(Default::default);
            *map.entry(salt.to_vec())
                .or_insert_with(|| derive_key(secret, salt).unwrap())
        };
        let cipher = Aes256Gcm16::new_from_slice(&key).unwrap();
        let iv = [7u8; 16];
        let sealed = cipher
            .encrypt(aes_gcm::Nonce::from_slice(&iv), plaintext.as_bytes())
            .unwrap();
        let (ct, tag) = sealed.split_at(sealed.len() - 16);
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        format!("enc:v1:{}:{}:{}", hex(&iv), hex(ct), hex(tag))
    }

    fn fixture_db() -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("storage.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE provider_nodes (id TEXT PRIMARY KEY, type TEXT NOT NULL, name TEXT NOT NULL,
               prefix TEXT, api_type TEXT, base_url TEXT, chat_path TEXT, created_at TEXT, updated_at TEXT);
             CREATE TABLE provider_connections (id TEXT PRIMARY KEY, provider TEXT NOT NULL, auth_type TEXT,
               name TEXT, email TEXT, priority INTEGER DEFAULT 0, is_active INTEGER DEFAULT 1,
               access_token TEXT, refresh_token TEXT, expires_at TEXT, project_id TEXT,
               api_key TEXT, id_token TEXT, provider_specific_data TEXT, default_model TEXT,
               created_at TEXT, updated_at TEXT);
             CREATE TABLE combos (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, data TEXT NOT NULL,
               created_at TEXT, updated_at TEXT);
             CREATE TABLE api_keys (id TEXT PRIMARY KEY, name TEXT NOT NULL, key TEXT NOT NULL UNIQUE,
               key_hash TEXT, key_prefix TEXT, machine_id TEXT, created_at TEXT, expires_at TEXT, is_active INTEGER);
             CREATE TABLE key_value (namespace TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,
               PRIMARY KEY (namespace, key));
             CREATE TABLE usage_history (id INTEGER PRIMARY KEY AUTOINCREMENT, provider TEXT,
               model TEXT, connection_id TEXT, api_key_id TEXT, api_key_name TEXT,
               tokens_input INTEGER DEFAULT 0, tokens_output INTEGER DEFAULT 0,
               tokens_cache_read INTEGER DEFAULT 0, tokens_cache_creation INTEGER DEFAULT 0,
               tokens_reasoning INTEGER DEFAULT 0, status TEXT, success INTEGER DEFAULT 1,
               latency_ms INTEGER DEFAULT 0, endpoint TEXT, account_label TEXT,
               timestamp TEXT NOT NULL);
             CREATE TABLE call_logs (id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, path TEXT,
               status INTEGER, model TEXT, requested_model TEXT, provider TEXT, account TEXT,
               duration INTEGER DEFAULT 0, tokens_in INTEGER DEFAULT 0,
               tokens_out INTEGER DEFAULT 0, combo_name TEXT, request_body TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO provider_nodes VALUES ('openai-compatible-acme','openai','Acme','ac','chat','https://acme.example/v1',NULL,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let enc_key = enc_v1(SECRET, "sk-acme-live-key");
        let psd = json!({"baseUrl": "https://acme.example/v1", "consoleApiKey": enc_v1(SECRET, "console-secret")}).to_string();
        conn.execute(
            "INSERT INTO provider_connections (id,provider,auth_type,name,priority,is_active,api_key,provider_specific_data,default_model,created_at,updated_at)
             VALUES ('conn-1','openai-compatible-acme','apikey','Acme main',1,1,?1,?2,'acme-large','2026-01-02T00:00:00Z','2026-01-02T00:00:00Z')",
            rusqlite::params![enc_key, psd],
        )
        .unwrap();
        // Plaintext passthrough + OAuth tokens, legacy dynamic-salt envelope.
        let dynamic_salt = {
            use sha2::{Digest, Sha256};
            Sha256::digest(SECRET.as_bytes())[..16].to_vec()
        };
        conn.execute(
            "INSERT INTO provider_connections (id,provider,auth_type,name,priority,is_active,access_token,refresh_token,api_key,created_at,updated_at)
             VALUES ('conn-2','anthropic','oauth','Claude sub',0,1,?1,'plain-refresh','sk-plain-key','2026-01-03T00:00:00Z','2026-01-03T00:00:00Z')",
            rusqlite::params![enc_v1_salt(SECRET, &dynamic_salt, "oauth-access-token")],
        )
        .unwrap();
        let combo = json!({
            "name": "daily",
            "strategy": "round_robin",
            "models": [
                {"provider": "ac", "model": "acme-large", "weight": 2, "connectionId": "conn-1"},
                "anthropic/claude-sonnet"
            ]
        })
        .to_string();
        conn.execute(
            "INSERT INTO combos VALUES ('combo-1','daily',?1,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
            rusqlite::params![combo],
        )
        .unwrap();
        // Decryptable raw gateway key + a hash-only row.
        conn.execute(
            "INSERT INTO api_keys (id,name,key,key_hash,key_prefix,created_at,is_active) VALUES ('k1','laptop',?1,'deadbeef','sk-live','2026-01-01T00:00:00Z',1)",
            rusqlite::params![enc_v1(SECRET, "sk-live-gateway-key")],
        )
        .unwrap();
        let hash = "a".repeat(64);
        conn.execute(
            "INSERT INTO api_keys (id,name,key,key_hash,created_at,is_active) VALUES ('k2','old',?1,?1,'2026-01-01T00:00:00Z',1)",
            rusqlite::params![hash],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO key_value VALUES ('settings','defaultStrategy','\"least-used\"');
             INSERT INTO key_value VALUES ('settings','theme','\"dark\"');
             INSERT INTO key_value VALUES ('settings','someTsOnlyKnob','true');
             INSERT INTO key_value VALUES ('modelAliases','fast','\"acme/acme-large\"');",
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO usage_history (provider,model,connection_id,api_key_name,tokens_input,tokens_output,tokens_cache_read,status,success,latency_ms,endpoint,account_label,timestamp)
               VALUES ('openai-compatible-acme','acme-large','conn-1','laptop',1000,200,300,'success',1,1500,'/v1/chat/completions','Acme main','2026-01-05T10:00:00Z');
             INSERT INTO usage_history (provider,model,tokens_input,tokens_output,status,success,latency_ms,timestamp)
               VALUES ('anthropic','claude-sonnet',500,50,'rate_limited',0,300,'2026-01-06T10:00:00Z');
             INSERT INTO usage_history (provider,model,tokens_input,tokens_output,timestamp)
               VALUES ('anthropic','claude-sonnet',1,1,'not-a-timestamp');
             INSERT INTO call_logs VALUES ('call-1','2026-01-05T10:00:00Z','/v1/chat/completions',200,'acme-large','ac/acme-large','openai-compatible-acme','Acme main',1500,1000,200,'daily','secret body');",
        )
        .unwrap();
        drop(conn);
        std::fs::read(&path).unwrap()
    }

    #[test]
    fn preview_counts_credentials_and_blocks_without_key() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = fixture_db();
        let report =
            import_sqlite(dir.path(), &bytes, &[], ImportMode::Merge, true, false).unwrap();
        assert_eq!(report.counts.provider_connections, 2);
        assert_eq!(report.counts.provider_nodes, 1);
        assert_eq!(report.counts.combos, 1);
        assert_eq!(report.counts.api_keys, 2);
        // usage_history wins over call_logs (same requests, no double count);
        // the unreadable-timestamp row is skipped, not silently dropped.
        assert_eq!(report.counts.usage_history, 3);
        assert_eq!(report.imported.usage_history, 2);
        assert!(report.warnings.iter().any(|w| w.contains("call_logs")));
        assert!(report.skipped.iter().any(|s| s.kind == "usage_history"));
        // enc: conn-1 api_key + psd consoleApiKey + conn-2 access + k1 key.
        assert_eq!(report.credentials.encrypted_fields, 4);
        assert_eq!(report.credentials.decrypted_fields, 0);
        assert_eq!(report.credentials.plaintext_fields, 2);
        assert_eq!(report.credentials.undecryptable_fields, 4);
        assert!(report.blocked);
        assert!(report
            .block_reason
            .as_deref()
            .unwrap()
            .contains("STORAGE_ENCRYPTION_KEY"));
        // Hash-only key reported, decryptable one counted as would-import
        // only when it can actually decrypt: here it is skipped too.
        assert!(report
            .skipped
            .iter()
            .any(|s| s.kind == "api_key" && s.reason.contains("hash-only")));
        assert_eq!(report.imported.api_keys, 0);
        // Dry run wrote nothing.
        assert!(!dir.path().join("provider-connections.json").exists());
    }

    #[test]
    fn apply_without_key_is_refused_unless_explicit() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = fixture_db();
        let err =
            import_sqlite(dir.path(), &bytes, &[], ImportMode::Merge, false, false).unwrap_err();
        assert_eq!(err.status, 409);
        assert!(err.report.is_some_and(|r| r.blocked));
        assert!(!dir.path().join("provider-connections.json").exists());

        let report =
            import_sqlite(dir.path(), &bytes, &[], ImportMode::Merge, false, true).unwrap();
        assert!(report.blocked);
        let conns: Vec<ProviderConnection> = read_doc(dir.path(), "provider-connections.json")
            .unwrap()
            .unwrap();
        assert_eq!(conns.len(), 2);
        assert!(conns
            .iter()
            .all(|c| c.api_key.as_deref() != Some("sk-acme-live-key")));
    }

    #[test]
    fn apply_with_key_imports_credentials_everywhere() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = fixture_db();
        let secrets = secrets_from_env_text(&format!(
            "# ts install\nSTORAGE_ENCRYPTION_KEY=\"{SECRET}\"\nJWT_SECRET=whatever\n"
        ));
        assert_eq!(secrets, vec![SECRET.to_string()]);
        let report = import_sqlite(
            dir.path(),
            &bytes,
            &secrets,
            ImportMode::Merge,
            false,
            false,
        )
        .unwrap();
        assert!(!report.blocked);
        assert_eq!(report.credentials.decrypted_fields, 4);
        assert_eq!(report.imported.provider_connections, 2);
        assert_eq!(report.imported.combos, 1);
        assert_eq!(report.imported.api_keys, 1);
        assert_eq!(report.imported.usage_history, 2);
        assert!(report.written.iter().any(|w| w == "history.db"));
        let hist = rusqlite::Connection::open(dir.path().join("history.db")).unwrap();
        let rows: Vec<(String, Option<String>, i64, i64, i64)> = {
            let mut stmt = hist
                .prepare("SELECT model, provider, status, prompt_tokens, cache_read_tokens FROM history ORDER BY ts_ms")
                .unwrap();
            stmt.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
        };
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "acme-large");
        assert_eq!(rows[0].1.as_deref(), Some("acme")); // node provider remap
        assert_eq!(rows[0].2, 200);
        assert_eq!(rows[0].3, 1000);
        assert_eq!(rows[0].4, 300);
        assert_eq!(rows[1].2, 429);
        assert!(report.restart_required);

        let conns: Vec<ProviderConnection> = read_doc(dir.path(), "provider-connections.json")
            .unwrap()
            .unwrap();
        let acme = conns.iter().find(|c| c.id == "conn-1").unwrap();
        assert_eq!(acme.provider, "acme");
        assert_eq!(acme.custom_kind.as_deref(), Some("openai"));
        assert_eq!(acme.api_key.as_deref(), Some("sk-acme-live-key"));
        assert_eq!(acme.base_url.as_deref(), Some("https://acme.example/v1"));
        assert_eq!(acme.model_list, vec!["acme-large".to_string()]);
        let psd = acme.oauth.provider_specific_data.as_ref().unwrap();
        assert_eq!(psd["consoleApiKey"], json!("console-secret"));

        let anthropic = conns.iter().find(|c| c.id == "conn-2").unwrap();
        assert_eq!(anthropic.api_key.as_deref(), Some("sk-plain-key"));
        assert_eq!(
            anthropic.oauth.access_token.as_deref(),
            Some("oauth-access-token")
        );
        assert_eq!(
            anthropic.oauth.refresh_token.as_deref(),
            Some("plain-refresh")
        );

        let combos: Vec<ManagedCombo> = read_doc(dir.path(), "combos.json").unwrap().unwrap();
        assert_eq!(combos[0].strategy.as_deref(), Some("round-robin"));
        assert_eq!(combos[0].targets[0].target, "acme/acme-large");
        assert_eq!(
            combos[0].targets[0].connection_id.as_deref(),
            Some("conn-1")
        );

        let keys: Vec<ApiKeyEntry> = read_doc(dir.path(), "api-keys.json").unwrap().unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key, "sk-live-gateway-key");

        let settings: Settings = read_doc(dir.path(), "settings.json").unwrap().unwrap();
        assert_eq!(settings.proxy_defaults.default_strategy, "least-used");
        assert_eq!(settings.ui.theme, "dark");

        let prefixes: BTreeMap<String, String> = read_doc(dir.path(), "provider-prefixes.json")
            .unwrap()
            .unwrap();
        assert_eq!(prefixes.get("acme").map(String::as_str), Some("ac"));
    }

    #[test]
    fn wrong_key_blocks_and_merge_keeps_existing_rows() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = fixture_db();
        let report = import_sqlite(
            dir.path(),
            &bytes,
            &["not-the-key".to_string()],
            ImportMode::Merge,
            true,
            false,
        )
        .unwrap();
        assert!(report.blocked);
        assert_eq!(report.credentials.decrypted_fields, 0);

        // Pre-existing connection survives a merge; replace drops it.
        std::fs::write(
            dir.path().join("provider-connections.json"),
            json!([{"id": "keep-me", "provider": "openai", "name": "Keep", "api_key": "sk-keep"}])
                .to_string(),
        )
        .unwrap();
        let secrets = vec![SECRET.to_string()];
        import_sqlite(
            dir.path(),
            &bytes,
            &secrets,
            ImportMode::Merge,
            false,
            false,
        )
        .unwrap();
        let conns: Vec<ProviderConnection> = read_doc(dir.path(), "provider-connections.json")
            .unwrap()
            .unwrap();
        assert!(conns.iter().any(|c| c.id == "keep-me"));
        import_sqlite(
            dir.path(),
            &bytes,
            &secrets,
            ImportMode::Replace,
            false,
            false,
        )
        .unwrap();
        let conns: Vec<ProviderConnection> = read_doc(dir.path(), "provider-connections.json")
            .unwrap()
            .unwrap();
        assert!(!conns.iter().any(|c| c.id == "keep-me"));
        assert_eq!(conns.len(), 2);
    }

    #[test]
    fn rejects_non_sqlite_and_foreign_databases() {
        let dir = tempfile::tempdir().unwrap();
        let err = import_sqlite(
            dir.path(),
            b"{\"not\": \"sqlite\"}",
            &[],
            ImportMode::Merge,
            true,
            false,
        )
        .unwrap_err();
        assert_eq!(err.status, 400);

        let other = tempfile::tempdir().unwrap();
        let path = other.path().join("x.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE unrelated (id TEXT)")
            .unwrap();
        drop(conn);
        let bytes = std::fs::read(&path).unwrap();
        let err =
            import_sqlite(dir.path(), &bytes, &[], ImportMode::Merge, true, false).unwrap_err();
        assert!(err.message.contains("no OmniRoute tables"));
    }

    #[test]
    fn oversize_text_and_blob_cells_refuse_instead_of_nulling() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE provider_connections (id TEXT, api_key TEXT);")
            .unwrap();
        let huge = "x".repeat(MAX_CELL_BYTES + 1);
        conn.execute(
            "INSERT INTO provider_connections VALUES ('c1', ?1)",
            rusqlite::params![huge],
        )
        .unwrap();
        let err = table_rows(&conn, "provider_connections").unwrap_err();
        assert_eq!(err.status, 400);
        assert!(
            err.message.contains("provider_connections"),
            "{}",
            err.message
        );
        assert!(err.message.contains("api_key"), "{}", err.message);
        assert!(err.message.contains("oversize"), "{}", err.message);
        assert!(
            !err.message.contains("xxxx"),
            "cell content leaked: {}",
            err.message
        );

        conn.execute("DELETE FROM provider_connections", [])
            .unwrap();
        conn.execute(
            "INSERT INTO provider_connections VALUES ('c1', ?1)",
            rusqlite::params![vec![b'x'; MAX_CELL_BYTES + 1]],
        )
        .unwrap();
        let err = table_rows(&conn, "provider_connections").unwrap_err();
        assert!(err.message.contains("oversize"), "{}", err.message);

        // Exactly at the cap still imports.
        conn.execute("DELETE FROM provider_connections", [])
            .unwrap();
        conn.execute(
            "INSERT INTO provider_connections VALUES ('c1', ?1)",
            rusqlite::params!["x".repeat(MAX_CELL_BYTES)],
        )
        .unwrap();
        let rows = table_rows(&conn, "provider_connections").unwrap().unwrap();
        assert_eq!(
            rows[0].get("api_key").and_then(Value::as_str).map(str::len),
            Some(MAX_CELL_BYTES)
        );
    }

    #[test]
    fn oversize_usage_text_cell_refuses_import() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("storage.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE usage_history (id INTEGER PRIMARY KEY, provider TEXT, timestamp TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage_history VALUES (1, ?1, '2026-01-01T00:00:00Z')",
            rusqlite::params!["x".repeat(MAX_CELL_BYTES + 1)],
        )
        .unwrap();
        drop(conn);
        let bytes = std::fs::read(&path).unwrap();
        let err =
            import_sqlite(dir.path(), &bytes, &[], ImportMode::Merge, true, false).unwrap_err();
        assert!(err.message.contains("usage_history"), "{}", err.message);
        assert!(err.message.contains("provider"), "{}", err.message);
        assert!(err.message.contains("oversize"), "{}", err.message);
    }

    #[test]
    fn env_secret_extraction_handles_quotes_comments_and_old_reading() {
        assert_eq!(
            secrets_from_env_text("STORAGE_ENCRYPTION_KEY=abc=def= # note\n"),
            vec!["abc=def=".to_string(), "abc".to_string()]
        );
        assert_eq!(
            secrets_from_env_text("export STORAGE_ENCRYPTION_KEY='quoted key'\n"),
            vec!["quoted key".to_string()]
        );
        assert!(secrets_from_env_text("JWT_SECRET=x\n").is_empty());
    }

    #[test]
    fn unknown_envelope_version_blocks_instead_of_importing_as_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("storage.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE provider_connections (id TEXT, provider TEXT, api_key TEXT);
             INSERT INTO provider_connections VALUES ('c1','acme','enc:v2:aa:bb:cc');",
        )
        .unwrap();
        drop(conn);
        let bytes = std::fs::read(&path).unwrap();
        let report =
            import_sqlite(dir.path(), &bytes, &[], ImportMode::Merge, true, false).unwrap();
        assert!(report.blocked);
        assert_eq!(report.credentials.undecryptable_fields, 1);
        assert_eq!(report.credentials.plaintext_fields, 0);
    }

    #[test]
    fn usage_reimport_dedupes_and_replace_deletes_existing_history() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = fixture_db();
        let secrets = vec![SECRET.to_string()];
        import_sqlite(
            dir.path(),
            &bytes,
            &secrets,
            ImportMode::Merge,
            false,
            false,
        )
        .unwrap();

        // Preview of the same backup: everything already here.
        let report =
            import_sqlite(dir.path(), &bytes, &secrets, ImportMode::Merge, true, false).unwrap();
        assert_eq!(report.existing_counts.usage_history, 2);
        assert_eq!(report.imported.usage_history, 0);
        assert_eq!(report.imported_created.usage_history, 0);
        assert_eq!(report.imported_updated.usage_history, 2);

        // Re-apply merge: still two rows, nothing double-counted.
        let report = import_sqlite(
            dir.path(),
            &bytes,
            &secrets,
            ImportMode::Merge,
            false,
            false,
        )
        .unwrap();
        assert_eq!(report.imported.usage_history, 0);
        let (existing, _) = crate::history::history_import_preview(dir.path(), &[]).unwrap();
        assert_eq!(existing, 2);

        // A native row survives merge but not replace; audit untouched.
        let native = crate::history::HistoryRecord {
            v: crate::history::SCHEMA_VERSION,
            seq: 1,
            boot: 1_700_000_000_000,
            ts_iso: String::new(),
            ts_ms: 1_700_000_000_000,
            model: "native".into(),
            combo: None,
            combo_known: false,
            routed_model: None,
            provider: None,
            account: None,
            requester: None,
            endpoint: String::new(),
            reasoning_effort: None,
            client_ip: None,
            status: 200,
            latency_ms: 1,
            tokens_saved: 0,
            compressed: false,
            prompt_tokens: 1,
            completion_tokens: 1,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            neurons: 0.0,
            stream: false,
            selection_reason: None,
            is_fallback: None,
            source_key: None,
            request_id: String::new(),
        };
        crate::history::import_history_rows(dir.path(), &[native], false).unwrap();
        let report = import_sqlite(
            dir.path(),
            &bytes,
            &secrets,
            ImportMode::Replace,
            true,
            false,
        )
        .unwrap();
        assert_eq!(report.will_delete.usage_history, 3);
        import_sqlite(
            dir.path(),
            &bytes,
            &secrets,
            ImportMode::Replace,
            false,
            false,
        )
        .unwrap();
        let (existing, _) = crate::history::history_import_preview(dir.path(), &[]).unwrap();
        assert_eq!(existing, 2);
    }

    #[test]
    fn call_logs_only_database_imports_usage_without_bodies() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("storage.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE call_logs (id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, path TEXT,
               status INTEGER, model TEXT, requested_model TEXT, provider TEXT, account TEXT,
               duration INTEGER, tokens_in INTEGER, tokens_out INTEGER,
               tokens_cache_read INTEGER, tokens_compressed INTEGER, combo_name TEXT,
               api_key_name TEXT, request_body TEXT, response_body TEXT);
             INSERT INTO call_logs VALUES ('c1','2026-02-01T00:00:00Z','/v1/messages',200,
               'claude-sonnet','daily','anthropic','Claude sub',900,700,80,100,40,'daily',
               'laptop','prompt secret','answer secret');",
        )
        .unwrap();
        drop(conn);
        let bytes = std::fs::read(&path).unwrap();
        let report =
            import_sqlite(dir.path(), &bytes, &[], ImportMode::Merge, false, false).unwrap();
        assert_eq!(report.counts.usage_history, 1);
        assert_eq!(report.imported.usage_history, 1);
        let hist = rusqlite::Connection::open(dir.path().join("history.db")).unwrap();
        let (model, combo, saved): (String, Option<String>, i64) = hist
            .query_row("SELECT model, combo, tokens_saved FROM history", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(model, "daily");
        assert_eq!(combo.as_deref(), Some("daily"));
        assert_eq!(saved, 40);
    }

    /// TS proxy registry + assignments, shaped like migrations 004/040/117.
    fn proxy_fixture_db(global_relay: bool) -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("storage.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE provider_connections (id TEXT PRIMARY KEY, provider TEXT NOT NULL,
               name TEXT, api_key TEXT, proxy_enabled INTEGER DEFAULT 1);
             CREATE TABLE key_value (namespace TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,
               PRIMARY KEY (namespace, key));
             CREATE TABLE proxy_registry (id TEXT PRIMARY KEY, name TEXT NOT NULL, type TEXT NOT NULL,
               host TEXT NOT NULL, port INTEGER NOT NULL, username TEXT, password TEXT,
               region TEXT, notes TEXT, status TEXT NOT NULL DEFAULT 'active',
               source TEXT NOT NULL DEFAULT 'manual', family TEXT NOT NULL DEFAULT 'auto',
               created_at TEXT, updated_at TEXT);
             CREATE TABLE proxy_assignments (id INTEGER PRIMARY KEY AUTOINCREMENT,
               proxy_id TEXT NOT NULL, scope TEXT NOT NULL, scope_id TEXT,
               position INTEGER NOT NULL DEFAULT 0, created_at TEXT, updated_at TEXT);
             INSERT INTO provider_connections VALUES ('conn-1','anthropic','Claude','sk-plain',1);
             INSERT INTO key_value VALUES ('settings','proxyEnabled','true');",
        )
        .unwrap();
        let relay_notes = json!({"relayAuthEnc": enc_v1(SECRET, "relay-token")}).to_string();
        let rows: Vec<(
            &str,
            &str,
            &str,
            &str,
            i64,
            Option<&str>,
            Option<String>,
            Option<String>,
            &str,
        )> = vec![
            (
                "px-http",
                "Main HTTP",
                "http",
                "proxy.example",
                8080,
                Some("alice"),
                Some(enc_v1(SECRET, "proxy-pass")),
                None,
                "active",
            ),
            (
                "px-socks",
                "Socks",
                "socks5",
                "192.0.2.10",
                1080,
                Some("bob"),
                Some("socks-pass".into()),
                None,
                "active",
            ),
            (
                "px-relay",
                "CF relay",
                "cloudflare",
                "relay.example",
                443,
                None,
                None,
                Some(relay_notes),
                "active",
            ),
            (
                "px-dead",
                "Dead",
                "http",
                "dead.example",
                3128,
                None,
                None,
                None,
                "dead",
            ),
            (
                "px-deno",
                "Deno",
                "deno",
                "deno.example",
                443,
                None,
                None,
                None,
                "active",
            ),
            (
                "px-global",
                "Global",
                "http",
                "global.example",
                8888,
                Some("gina"),
                Some(enc_v1(SECRET, "global-pass")),
                None,
                "active",
            ),
        ];
        for (id, name, kind, host, port, user, pass, notes, status) in rows {
            conn.execute(
                "INSERT INTO proxy_registry (id,name,type,host,port,username,password,notes,status)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                rusqlite::params![id, name, kind, host, port, user, pass, notes, status],
            )
            .unwrap();
        }
        let global_proxy = if global_relay {
            "px-relay"
        } else {
            "px-global"
        };
        conn.execute_batch(&format!(
            "INSERT INTO proxy_assignments (proxy_id,scope,scope_id,position) VALUES
               ('px-http','provider','anthropic',0),
               ('px-socks','provider','anthropic',1),
               ('px-socks','account','conn-1',0),
               ('{global_proxy}','global','__global__',0),
               ('px-http','combo','daily',0),
               ('px-dead','provider','openai',0);"
        ))
        .unwrap();
        drop(conn);
        std::fs::read(&path).unwrap()
    }

    #[test]
    fn proxy_registry_and_assignments_import_decrypt_and_map_scopes() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = proxy_fixture_db(false);
        let secrets = vec![SECRET.to_string()];
        let preview =
            import_sqlite(dir.path(), &bytes, &secrets, ImportMode::Merge, true, false).unwrap();
        assert_eq!(preview.counts.proxies, 6);
        assert_eq!(preview.counts.proxy_assignments, 6);
        assert_eq!(preview.imported.proxies, 5); // deno relay skipped
        assert_eq!(preview.imported.proxy_assignments, 3); // provider+account+global
        assert_eq!(preview.imported_created.proxies, 5);
        assert!(preview
            .skipped
            .iter()
            .any(|s| s.kind == "proxy" && s.reason.contains("deno")));
        assert!(preview
            .skipped
            .iter()
            .any(|s| s.reason.contains("combo-scope")));
        assert!(preview
            .skipped
            .iter()
            .any(|s| s.reason.contains("extra pool member")));
        assert!(preview
            .skipped
            .iter()
            .any(|s| s.reason.contains("disabled/dead")));
        assert_eq!(preview.credentials_by_kind["proxies"].decrypted_fields, 3);
        assert!(!dir.path().join("proxies.json").exists());

        let report = import_sqlite(
            dir.path(),
            &bytes,
            &secrets,
            ImportMode::Merge,
            false,
            false,
        )
        .unwrap();
        assert!(report.written.iter().any(|w| w == "proxies.json"));
        let store: ProxyStoreFile = read_doc(dir.path(), "proxies.json").unwrap().unwrap();
        assert_eq!(store.proxies.len(), 5);
        let http = store.proxies.iter().find(|p| p.id == "px-http").unwrap();
        assert_eq!(http.url, "http://proxy.example:8080");
        assert_eq!(http.username.as_deref(), Some("alice"));
        assert_eq!(http.password.as_deref(), Some("proxy-pass"));
        let relay = store.proxies.iter().find(|p| p.id == "px-relay").unwrap();
        assert_eq!(relay.kind, ProxyKind::CfRelay);
        assert_eq!(relay.url, "https://relay.example");
        assert_eq!(relay.relay_token.as_deref(), Some("relay-token"));
        let dead = store.proxies.iter().find(|p| p.id == "px-dead").unwrap();
        assert!(!dead.enabled);
        assert_eq!(
            store.provider_proxies.get("anthropic").map(String::as_str),
            Some("px-http")
        );
        assert!(!store.upstream.enabled);
        // Global tunnel assignment → settings egress fallback, credentials in.
        let settings: Settings = read_doc(dir.path(), "settings.json").unwrap().unwrap();
        assert_eq!(
            settings.proxy_defaults.egress_proxy_url.as_deref(),
            Some("http://gina:global-pass@global.example:8888")
        );
        // Account assignment → the connection's own proxy_url.
        let conns: Vec<ProviderConnection> = read_doc(dir.path(), "provider-connections.json")
            .unwrap()
            .unwrap();
        assert_eq!(
            conns[0].proxy_url.as_deref(),
            Some("socks5h://bob:socks-pass@192.0.2.10:1080")
        );

        // Re-import merge is idempotent: updates, no duplicates.
        let again = import_sqlite(
            dir.path(),
            &bytes,
            &secrets,
            ImportMode::Merge,
            false,
            false,
        )
        .unwrap();
        assert_eq!(again.imported_created.proxies, 0);
        assert_eq!(again.imported_updated.proxies, 5);
        let store: ProxyStoreFile = read_doc(dir.path(), "proxies.json").unwrap().unwrap();
        assert_eq!(store.proxies.len(), 5);
    }

    #[test]
    fn proxy_import_blocks_on_undecryptable_and_dedupes_manual_exit() {
        let bytes = proxy_fixture_db(false);
        let dir = tempfile::tempdir().unwrap();
        let preview =
            import_sqlite(dir.path(), &bytes, &[], ImportMode::Merge, true, false).unwrap();
        assert!(preview.blocked);
        assert_eq!(
            preview.credentials_by_kind["proxies"].undecryptable_fields,
            3
        );
        let err =
            import_sqlite(dir.path(), &bytes, &[], ImportMode::Merge, false, false).unwrap_err();
        assert_eq!(err.status, 409);
        // Explicit without-credentials: pool lands, passwords absent.
        import_sqlite(dir.path(), &bytes, &[], ImportMode::Merge, false, true).unwrap();
        let store: ProxyStoreFile = read_doc(dir.path(), "proxies.json").unwrap().unwrap();
        let http = store.proxies.iter().find(|p| p.id == "px-http").unwrap();
        assert_eq!(http.password, None);

        // A hand-added copy of the same exit is updated in place, and the
        // provider assignment points at the surviving id.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("proxies.json"),
            json!({"proxies": [{"id": "manual-1", "name": "Mine", "kind": "http",
                    "url": "http://proxy.example:8080", "username": "alice", "enabled": true}],
                   "provider_proxies": {}, "upstream": {"enabled": false}})
            .to_string(),
        )
        .unwrap();
        let secrets = vec![SECRET.to_string()];
        let report = import_sqlite(
            dir.path(),
            &bytes,
            &secrets,
            ImportMode::Merge,
            false,
            false,
        )
        .unwrap();
        assert_eq!(report.imported_updated.proxies, 1);
        let store: ProxyStoreFile = read_doc(dir.path(), "proxies.json").unwrap().unwrap();
        assert_eq!(store.proxies.len(), 5);
        assert!(store.proxies.iter().any(|p| p.id == "manual-1"));
        assert!(!store.proxies.iter().any(|p| p.id == "px-http"));
        assert_eq!(
            store.provider_proxies.get("anthropic").map(String::as_str),
            Some("manual-1")
        );
    }

    #[test]
    fn proxy_import_changed_exit_resets_verdict_same_exit_keeps_failure() {
        let bytes = proxy_fixture_db(false);
        let secrets = vec![SECRET.to_string()];
        let now = crate::server::security::now_ms() as u64;

        // Same id, different exit: the stored record probed ok (then
        // failed) at the *old* host. The import must not inherit that
        // verdict onto the new exit — untested, probe metadata gone —
        // or distribute would hand it out as Alive.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("proxies.json"),
            json!({"proxies": [{"id": "px-http", "name": "Old", "kind": "http",
                    "url": "http://old.example:3128", "username": "alice",
                    "password": "proxy-pass", "enabled": true,
                    "last_ok_ms": now, "last_error": "connection refused",
                    "latency_ms": 42}],
                   "provider_proxies": {}, "upstream": {"enabled": false},
                   "probe_meta": {"px-http": {"last_probe_ms": now, "state": "failed"}}})
            .to_string(),
        )
        .unwrap();
        import_sqlite(dir.path(), &bytes, &secrets, ImportMode::Merge, false, false).unwrap();
        let store: ProxyStoreFile = read_doc(dir.path(), "proxies.json").unwrap().unwrap();
        let http = store.proxies.iter().find(|p| p.id == "px-http").unwrap();
        assert_eq!(http.url, "http://proxy.example:8080");
        assert_eq!(http.last_ok_ms, None, "changed exit inherited the old verdict");
        assert_eq!(http.last_error, None);
        assert_eq!(http.latency_ms, None);
        assert!(
            !store.probe_meta.contains_key("px-http"),
            "changed exit kept the old probe metadata"
        );

        // Same exit under a hand-made id, known dead: the failure (and
        // its probe metadata) survives the re-import instead of being
        // cleared into a fresh-looking Alive.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("proxies.json"),
            json!({"proxies": [{"id": "manual-1", "name": "Mine", "kind": "http",
                    "url": "http://proxy.example:8080", "username": "alice",
                    "password": "proxy-pass", "enabled": true,
                    "last_ok_ms": now, "last_error": "connection refused",
                    "latency_ms": 42}],
                   "provider_proxies": {}, "upstream": {"enabled": false},
                   "probe_meta": {"manual-1": {"last_probe_ms": now, "state": "failed"}}})
            .to_string(),
        )
        .unwrap();
        import_sqlite(dir.path(), &bytes, &secrets, ImportMode::Merge, false, false).unwrap();
        let store: ProxyStoreFile = read_doc(dir.path(), "proxies.json").unwrap().unwrap();
        let manual = store.proxies.iter().find(|p| p.id == "manual-1").unwrap();
        assert_eq!(manual.last_ok_ms, Some(now));
        assert_eq!(
            manual.last_error.as_deref(),
            Some("connection refused"),
            "same-exit re-import cleared the known failure"
        );
        assert_eq!(manual.latency_ms, Some(42));
        assert_eq!(
            store.probe_meta.get("manual-1").map(|m| m.state.as_str()),
            Some("failed")
        );
    }

    #[test]
    fn proxy_replace_resets_pool_and_global_relay_becomes_chain() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("proxies.json"),
            json!({"proxies": [{"id": "old-1", "name": "Old", "kind": "http",
                    "url": "http://old.example:3128", "enabled": true}],
                   "provider_proxies": {"openai": "old-1"},
                   "upstream": {"enabled": true, "proxy_id": "old-1"}})
            .to_string(),
        )
        .unwrap();
        let bytes = proxy_fixture_db(true);
        let secrets = vec![SECRET.to_string()];
        let preview = import_sqlite(
            dir.path(),
            &bytes,
            &secrets,
            ImportMode::Replace,
            true,
            false,
        )
        .unwrap();
        assert_eq!(preview.existing_counts.proxies, 1);
        assert_eq!(preview.will_delete.proxies, 1);
        assert_eq!(preview.will_delete.proxy_assignments, 1);
        import_sqlite(
            dir.path(),
            &bytes,
            &secrets,
            ImportMode::Replace,
            false,
            false,
        )
        .unwrap();
        let store: ProxyStoreFile = read_doc(dir.path(), "proxies.json").unwrap().unwrap();
        assert!(!store.proxies.iter().any(|p| p.id == "old-1"));
        assert!(!store.provider_proxies.contains_key("openai"));
        // Global Cloudflare relay → upstream chain, no egress URL.
        assert!(store.upstream.enabled);
        assert_eq!(store.upstream.proxy_id.as_deref(), Some("px-relay"));
        let settings: Settings = read_doc(dir.path(), "settings.json").unwrap().unwrap();
        assert_eq!(settings.proxy_defaults.egress_proxy_url, None);
    }

    #[test]
    fn legacy_relay_record_keeps_its_token() {
        // Legacy proxyConfig relays carry relayAuth on the value or in
        // notes; either way the imported record must not be tokenless.
        let mut decryptor = Decryptor::new(&[]);
        let direct = legacy_proxy_record(
            &mut decryptor,
            "legacy-1".into(),
            "legacy relay".into(),
            &json!({"type": "cloudflare", "host": "relay.example", "port": 443,
                    "relayAuth": "legacy-token"}),
        )
        .unwrap();
        assert_eq!(direct.kind, ProxyKind::CfRelay);
        assert_eq!(direct.url, "https://relay.example");
        assert_eq!(direct.relay_token.as_deref(), Some("legacy-token"));

        let noted = legacy_proxy_record(
            &mut decryptor,
            "legacy-2".into(),
            "legacy relay".into(),
            &json!({"type": "cloudflare", "host": "relay.example", "port": 443,
                    "notes": "{\"relayAuth\":\"noted-token\"}"}),
        )
        .unwrap();
        assert_eq!(noted.relay_token.as_deref(), Some("noted-token"));
    }

    #[test]
    fn corrupt_existing_document_aborts_instead_of_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("provider-connections.json"), "{not json").unwrap();
        let bytes = fixture_db();
        let err = import_sqlite(
            dir.path(),
            &bytes,
            &[SECRET.to_string()],
            ImportMode::Merge,
            false,
            false,
        )
        .unwrap_err();
        assert!(err.message.contains("corrupt"), "{}", err.message);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("provider-connections.json")).unwrap(),
            "{not json"
        );
    }
    #[test]
    fn skipped_groups_repeat_reasons_and_settings_map_equivalents() {
        let mut mapped = Mapped {
            connections: Vec::new(),
            extras: HashMap::new(),
            prefixes: BTreeMap::new(),
            combos: Vec::new(),
            api_keys: Vec::new(),
            settings_patch: Vec::new(),
            system_prompt: None,
            proxies: Vec::new(),
            provider_proxies: BTreeMap::new(),
            global_egress: None,
            account_proxies: Vec::new(),
            account_proxy_pins: Vec::new(),
            proxy_enabled_global: true,
            connection_proxy_disabled: HashSet::new(),
            model_aliases: BTreeMap::new(),
            managed_alias_names: HashSet::new(),
            model_fanouts: Vec::new(),
            capability_overrides: Vec::new(),
            compression_patch: Vec::new(),
            legacy_proxies: Vec::new(),
            legacy_provider_proxies: BTreeMap::new(),
            usage: Vec::new(),
            usage_source: None,
            counts: TableCounts::default(),
            imported: TableCounts::default(),
            skipped: Vec::new(),
            skipped_total: 0,
            warnings: Vec::new(),
        };
        for _ in 0..90 {
            mapped.skip("proxy_assignment", "account", "proxyEnabled is off; inert");
        }
        assert_eq!(mapped.skipped.len(), 1);
        assert_eq!(mapped.skipped[0].count, 90);
        assert_eq!(mapped.skipped_total, 90);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("storage.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE key_value (namespace TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,
               PRIMARY KEY (namespace, key));
             INSERT INTO key_value VALUES
               ('settings','promptCacheEnabled','true'),
               ('settings','promptCacheStrategy','\"aggressive\"'),
               ('settings','ringBufferSize','2000'),
               ('settings','semanticCacheEnabled','true');",
        )
        .unwrap();
        drop(conn);
        let bytes = std::fs::read(&path).unwrap();
        let report =
            import_sqlite(dir.path(), &bytes, &[], ImportMode::Merge, false, false).unwrap();
        assert_eq!(report.imported.settings, 3);
        let settings_skip = report
            .skipped
            .iter()
            .find(|entry| entry.kind == "settings")
            .expect("semantic cache has no equivalent");
        assert!(settings_skip.reason.contains("semanticCacheEnabled"));
        assert!(!settings_skip.reason.contains("promptCache"));
        assert!(!settings_skip.reason.contains("ringBufferSize"));
        let settings: Settings = read_doc(dir.path(), "settings.json").unwrap().unwrap();
        assert!(settings.prompt_cache.cache_system_prompts);
        assert!(settings.prompt_cache.cache_tool_definitions);
        assert_eq!(settings.log_retention.max_entries, 2000);
    }
    #[test]
    fn proxy_assignments_preserved_while_proxy_enabled_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("storage.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE provider_connections (id TEXT PRIMARY KEY, provider TEXT NOT NULL,
               name TEXT, api_key TEXT, proxy_enabled INTEGER DEFAULT 1);
             CREATE TABLE provider_nodes (id TEXT PRIMARY KEY, type TEXT, name TEXT,
               prefix TEXT, api_type TEXT, base_url TEXT, chat_path TEXT);
             CREATE TABLE combos (id TEXT PRIMARY KEY, name TEXT, data TEXT, is_active INTEGER);
             CREATE TABLE key_value (namespace TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,
               PRIMARY KEY (namespace, key));
             CREATE TABLE proxy_registry (id TEXT PRIMARY KEY, name TEXT NOT NULL, type TEXT NOT NULL,
               host TEXT NOT NULL, port INTEGER NOT NULL, username TEXT, password TEXT,
               status TEXT NOT NULL DEFAULT 'active');
             CREATE TABLE proxy_assignments (id INTEGER PRIMARY KEY AUTOINCREMENT,
               proxy_id TEXT NOT NULL, scope TEXT NOT NULL, scope_id TEXT,
               position INTEGER NOT NULL DEFAULT 0);
             INSERT INTO provider_connections VALUES ('conn-1','anthropic','Claude','sk-plain',1);
             INSERT INTO provider_nodes VALUES ('node-1','openai-compatible','DPSK','DPSK','chat','https://api.example/v1',NULL);
             INSERT INTO combos VALUES ('c1','daily','{\"strategy\":\"strict-random\",\"models\":[\"anthropic/claude\"]}',1);
             INSERT INTO combos VALUES ('c2','share','{\"strategy\":\"quota-share\",\"models\":[\"anthropic/claude\"]}',1);
             INSERT INTO key_value VALUES ('settings','proxyEnabled','false');
             INSERT INTO proxy_registry VALUES ('px-1','Main','http','proxy.example',8080,NULL,NULL,'active');
             INSERT INTO proxy_assignments (proxy_id,scope,scope_id) VALUES
               ('px-1','provider','anthropic'),('px-1','account','conn-1'),('px-1','global','__global__');",
        )
        .unwrap();
        drop(conn);
        let bytes = std::fs::read(&path).unwrap();
        let report =
            import_sqlite(dir.path(), &bytes, &[], ImportMode::Replace, false, false).unwrap();
        assert_eq!(report.imported.proxy_assignments, 3, "{:?}", report.skipped);
        assert!(!report.skipped.iter().any(|e| e.kind == "proxy_assignment"));
        assert!(report
            .warnings
            .iter()
            .any(|w| w.contains("assignments imported as configured")));
        assert!(!report
            .warnings
            .iter()
            .any(|w| w.contains("unknown strategy")));
        let store: serde_json::Value = read_doc(dir.path(), "proxies.json").unwrap().unwrap();
        assert_eq!(store["proxies_enabled"], false);
        assert_eq!(store["provider_proxies"]["anthropic"], "px-1");
        let prefixes: BTreeMap<String, String> = read_doc(dir.path(), "provider-prefixes.json")
            .unwrap()
            .unwrap();
        assert!(prefixes.values().any(|v| v == "DPSK"), "{prefixes:?}");
        let combos: Vec<ManagedCombo> = read_doc(dir.path(), "combos.json").unwrap().unwrap();
        assert!(combos
            .iter()
            .any(|c| c.strategy.as_deref() == Some("random")));
        assert!(combos
            .iter()
            .any(|c| c.strategy.as_deref() == Some("smart")));
    }
    #[test]
    fn key_value_namespaces_and_relay_account_pin_import() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("storage.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE provider_connections (id TEXT PRIMARY KEY, provider TEXT NOT NULL,
               name TEXT, api_key TEXT, proxy_enabled INTEGER DEFAULT 1);
             CREATE TABLE key_value (namespace TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,
               PRIMARY KEY (namespace, key));
             CREATE TABLE proxy_registry (id TEXT PRIMARY KEY, name TEXT NOT NULL, type TEXT NOT NULL,
               host TEXT NOT NULL, port INTEGER NOT NULL, username TEXT, password TEXT,
               notes TEXT, status TEXT NOT NULL DEFAULT 'active');
             CREATE TABLE proxy_assignments (id INTEGER PRIMARY KEY AUTOINCREMENT,
               proxy_id TEXT NOT NULL, scope TEXT NOT NULL, scope_id TEXT,
               position INTEGER NOT NULL DEFAULT 0);
             INSERT INTO provider_connections VALUES ('conn-1','anthropic','Claude','sk-plain',1);
             INSERT INTO proxy_registry VALUES
               ('px-relay','CF relay','cloudflare','relay.example',443,NULL,NULL,NULL,'active');
             INSERT INTO proxy_assignments (proxy_id,scope,scope_id)
               VALUES ('px-relay','account','conn-1');",
        )
        .unwrap();
        let kv: Vec<(&str, &str, String)> = vec![
            (
                "modelAliases",
                "fast",
                json!("anthropic/claude-sonnet").to_string(),
            ),
            ("modelAliases", "cheap", json!("fast").to_string()),
            (
                "managedModelAliasNames",
                "names",
                json!(["cheap"]).to_string(),
            ),
            (
                "customModels",
                "anthropic",
                json!([{"id":"my-model","inputTokenLimit":123456,"supportsVision":true},
                       {"id":"secret-model","isHidden":true}])
                .to_string(),
            ),
            (
                "syncedAvailableModels",
                "anthropic:conn-1",
                json!([{"id":"claude-sonnet","contextWindow":200000}]).to_string(),
            ),
            (
                "modelCompatOverrides",
                "anthropic",
                json!([{"id":"claude-sonnet","supportsVision":true,
                        "normalizeToolCallId":true}])
                .to_string(),
            ),
            ("compression", "enabled", "true".to_string()),
            (
                "compression",
                "defaultMode",
                json!("aggressive").to_string(),
            ),
            ("compression", "autoTriggerTokens", "60000".to_string()),
            (
                "compression",
                "omniglyph",
                json!({"enabled":true}).to_string(),
            ),
            (
                "providerLimitsCache",
                "conn-1",
                json!({"quotas":[]}).to_string(),
            ),
            (
                "lkgp",
                "daily:claude",
                json!({"provider":"anthropic"}).to_string(),
            ),
            ("secrets", "jwtSecret", json!("never-copy-me").to_string()),
            (
                "feature_flags",
                "ARENA_ELO_SYNC_ENABLED",
                "true".to_string(),
            ),
            (
                "proxyConfig",
                "providers",
                json!({"openai":{"type":"http","host":"legacy.example","port":3128,
                                 "username":"u","password":"legacy-pass"}})
                .to_string(),
            ),
        ];
        for (namespace, key, value) in kv {
            conn.execute(
                "INSERT INTO key_value VALUES (?1,?2,?3)",
                rusqlite::params![namespace, key, value],
            )
            .unwrap();
        }
        drop(conn);
        let bytes = std::fs::read(&path).unwrap();
        let report =
            import_sqlite(dir.path(), &bytes, &[], ImportMode::Merge, false, false).unwrap();
        assert_eq!(report.imported.model_aliases, 2, "{:?}", report.skipped);
        assert_eq!(report.imported.custom_models, 2);
        assert_eq!(report.imported.proxy_assignments, 1, "{:?}", report.skipped);
        assert!(!report
            .skipped
            .iter()
            .any(|e| e.reason.contains("cannot pin a single connection")));
        assert!(report.warnings.iter().any(
            |w| w.contains("runtime caches not imported") && w.contains("providerLimitsCache")
        ));
        assert!(report
            .warnings
            .iter()
            .any(|w| w.contains("never imported") && w.contains("secrets")));
        assert!(report
            .warnings
            .iter()
            .any(|w| w.contains("ARENA_ELO_SYNC_ENABLED")));
        assert!(report.warnings.iter().any(|w| w.contains("omniglyph")));
        assert!(report
            .warnings
            .iter()
            .any(|w| w.contains("normalizeToolCallId")));
        assert!(!report
            .warnings
            .iter()
            .any(|w| w.contains("never-copy-me") || w.contains("legacy-pass")));

        let aliases: BTreeMap<String, String> =
            read_doc(dir.path(), "model-aliases.json").unwrap().unwrap();
        assert_eq!(
            aliases.get("fast").map(String::as_str),
            Some("anthropic/claude-sonnet")
        );
        let conns: Vec<ProviderConnection> = read_doc(dir.path(), "provider-connections.json")
            .unwrap()
            .unwrap();
        let claude = conns.iter().find(|c| c.id == "conn-1").unwrap();
        assert!(claude.model_list.contains(&"my-model".to_string()));
        assert!(claude.synced_models.contains(&"claude-sonnet".to_string()));
        assert!(claude.hidden_models.contains(&"secret-model".to_string()));
        assert_eq!(
            claude.model_metadata["my-model"].context_window,
            Some(123456)
        );
        assert_eq!(claude.proxy_url, None);
        let store: serde_json::Value = read_doc(dir.path(), "proxies.json").unwrap().unwrap();
        assert_eq!(store["account_proxies"]["conn-1"], "px-relay");
        assert_eq!(store["provider_proxies"]["openai"], "ts-legacy-openai");
        let overrides: serde_json::Value = read_doc(dir.path(), "model-capability-overrides.json")
            .unwrap()
            .unwrap();
        assert_eq!(overrides[0]["provider"], "anthropic");
        assert_eq!(overrides[0]["supports_vision"], true);
        let toml_text = std::fs::read_to_string(dir.path().join("omniroute.toml")).unwrap();
        assert!(toml_text.contains("[compression]"), "{toml_text}");
        assert!(toml_text.contains("60000"), "{toml_text}");

        // Re-import is idempotent for aliases and pins.
        let again =
            import_sqlite(dir.path(), &bytes, &[], ImportMode::Merge, false, false).unwrap();
        assert_eq!(again.imported_updated.model_aliases, 2);
        assert_eq!(again.imported_created.model_aliases, 0);

        // Selective import: aliases only, into a fresh dir. Accounts and
        // proxies stay out, and the preview lists every category.
        let dir2 = tempfile::tempdir().unwrap();
        let selection = ImportCategory::parse("aliases").unwrap();
        let preview = import_sqlite_selected(
            dir2.path(),
            &bytes,
            &[],
            ImportMode::Merge,
            true,
            false,
            Some(&selection),
        )
        .unwrap();
        assert_eq!(preview.selected_categories, vec!["aliases".to_string()]);
        assert!(preview
            .categories
            .iter()
            .any(|c| c.name == "accounts" && c.count == 1 && !c.selected));
        assert!(preview
            .categories
            .iter()
            .any(|c| c.name == "aliases" && c.count == 2 && c.selected));
        assert_eq!(preview.imported.provider_connections, 0);
        let applied = import_sqlite_selected(
            dir2.path(),
            &bytes,
            &[],
            ImportMode::Replace,
            false,
            false,
            Some(&selection),
        )
        .unwrap();
        assert!(applied.written.iter().any(|w| w == "model-aliases.json"));
        assert!(!dir2.path().join("provider-connections.json").exists());
        assert!(!dir2.path().join("proxies.json").exists());
        assert!(ImportCategory::parse("bogus").is_err());
        assert!(ImportCategory::parse("").is_err());
    }
}
