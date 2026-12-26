//! Secret redaction backend: mask secrets embedded in request *content*
//! before it is sent onward to a provider (Pedro's scope, 2026-12-18).
//!
//! This is deliberately not about the provider credentials the gateway
//! itself holds — those never leave through request content and are masked
//! on every management read already. This module is about the key a user
//! pastes into a prompt ("here is my token-router key: sk-…"), which today
//! would be forwarded verbatim to whichever provider serves the request,
//! written into that provider's logs, and kept in its prompt cache.
//!
//! Contract (Eli's dashboard panel, PRs #93/#94 — controls stay disabled
//! until this backend answers):
//!
//! ```text
//! GET/PUT /v1/security/secret-redaction
//! { enabled, mode: off|vault|placeholder|block,
//!   storage: ram|encrypted|lossy, label_style: masked|generic,
//!   categories: { provider_keys, generic, passwords, pii },
//!   restore_tool_args, counters: { <type>: count },
//!   overrides: { <api-key-id>: { enabled?, mode? } } }
//! ```
//!
//! Modes:
//! - `off` — send the plain secret (also the master `enabled: false`).
//! - `vault` — replace with a label, restore the real value in the final
//!   answer and, by default, in tool arguments (`restore_tool_args`;
//!   never in error bodies). Restoring into tool calls lets an agent set
//!   a secret locally; operators who do not want a model-chosen tool
//!   call to carry the real value can turn it off.
//! - `placeholder` — replace with a label, never restore.
//! - `block` — refuse the request (400) naming only types and counts.
//!
//! Storage: `ram` keeps the label→secret vault for the one request only;
//! `lossy` keeps nothing restorable (vault mode then behaves as
//! placeholder). `encrypted` persists label→secret entries in
//! `$DATA_DIR/secret-redaction-vault.json`, sealed with ChaCha20-Poly1305
//! under a passphrase the operator sets in the dashboard settings when
//! enabling the vault (`POST …/vault/unlock`, operator session only;
//! PBKDF2-HMAC-SHA256, 600k iterations, random salt in the vault header),
//! or supplied through the process environment —
//! `OMNIROUTE_REDACTION_VAULT_PASSPHRASE`, or
//! `OMNIROUTE_REDACTION_VAULT_KEY` (base64/hex, exactly 32 bytes). The
//! derived key lives in memory only: never stored beside the vault and
//! never logged, so a restart leaves a settings-unlocked vault locked
//! until the passphrase is entered again in settings. Entries are scoped to the requesting API key, expire
//! after `vault_ttl_hours`, and are capped in count and size. A label
//! minted in one request restores in a later request (same owner) while
//! the entry lives. Fail-closed throughout: with no key, a wrong key, or
//! a tampered vault file the vault is locked — masking still happens,
//! nothing is written in plaintext, an undecryptable file is never
//! overwritten, and a PUT *switching into* `encrypted` while locked is
//! refused with 422 rather than silently downgraded (edits that keep
//! already-saved encrypted storage still save while locked). Losing or changing the key makes
//! stored entries unrecoverable by design; delete the vault file to start
//! fresh under a new key. The GET document carries a server-owned
//! `vault` status object (`configured`, `key_source`, `locked`,
//! `vault_exists`, `needs_passphrase`, `entries`, `ttl_hours`,
//! `max_entries`, `error`) for the dashboard.
//!
//! Masking runs at the server layer, before compression, translation,
//! cache-affinity hashing and dispatch, so labels — never secrets — are
//! what compression, logs, history and the upstream ever see. The
//! explanatory note to the model is injected only when a secret was
//! actually detected in that request.
//!
//! Detection is a high-confidence catalogue, not entropy guessing: known
//! provider key shapes, PEM private keys, JWTs, bearer tokens, credential
//! assignments (`api_key = …`, `password: …`), URL userinfo passwords, and
//! (opt-in) email / Luhn-valid card numbers / SSNs. Unknown shapes are
//! labelled `[SECRET:unknown:n]`; a nearby word in the user's own text may
//! hint the label (`[SECRET:token-router:1]`) but the gateway never
//! guesses a provider name. Masked style instead shows a partial shape
//! (`[SECRET:sk-ran…ence]`) with no numbering unless two different secrets
//! mask identically; encrypted-vault labels append a random tag so they
//! stay unique across requests. Honest limit: a bare high-entropy string with
//! no known prefix and no credential context is not detected.

use crate::errors::ApiError;
use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};

pub const FILE_NAME: &str = "secret-redaction.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Categories {
    pub provider_keys: bool,
    pub generic: bool,
    pub passwords: bool,
    pub pii: bool,
}

impl Default for Categories {
    fn default() -> Self {
        Self {
            provider_keys: true,
            generic: true,
            passwords: true,
            // PII shapes (email, card) are common in legitimate prompts;
            // masking them is an explicit operator choice.
            pii: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct KeyOverride {
    pub enabled: Option<bool>,
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SecretRedactionConfig {
    pub enabled: bool,
    /// off | vault | placeholder | block
    pub mode: String,
    /// ram | encrypted | lossy (encrypted needs a configured vault key)
    pub storage: String,
    /// How long an encrypted-vault entry stays restorable.
    pub vault_ttl_hours: u64,
    /// masked | generic
    pub label_style: String,
    pub categories: Categories,
    pub restore_tool_args: bool,
    /// One-time migration marker: configs saved before tool-call restore
    /// became the default carry an explicit `false` nobody chose. On
    /// first load under the new default they flip to on; any later save
    /// is an explicit choice and is never flipped again.
    #[serde(default)]
    pub restore_tool_args_migrated: bool,
    /// Cumulative detections by type label.
    pub counters: BTreeMap<String, u64>,
    /// Per-API-key override, keyed by dashboard key id (`key_…`).
    pub overrides: BTreeMap<String, KeyOverride>,
}

impl Default for SecretRedactionConfig {
    fn default() -> Self {
        Self {
            // Off until the operator turns it on from the security panel:
            // masking changes what the model sees, and that is a product
            // choice, not a silent upgrade surprise.
            enabled: false,
            mode: "vault".into(),
            storage: "ram".into(),
            vault_ttl_hours: 24,
            label_style: "generic".into(),
            categories: Categories::default(),
            // On by default: restore only ever happens in vault mode
            // with ram/encrypted storage, and an agent asked to set a
            // secret locally needs the real value in its tool call.
            restore_tool_args: true,
            restore_tool_args_migrated: true,
            counters: BTreeMap::new(),
            overrides: BTreeMap::new(),
        }
    }
}

const MODES: [&str; 4] = ["off", "vault", "placeholder", "block"];

fn validate(cfg: &SecretRedactionConfig) -> Result<(), ApiError> {
    if !MODES.contains(&cfg.mode.as_str()) {
        return Err(ApiError::new(
            400,
            format!("mode must be one of {}", MODES.join("|")),
        ));
    }
    match cfg.storage.as_str() {
        "ram" | "encrypted" | "lossy" => {}
        other => {
            return Err(ApiError::new(
                400,
                format!("storage must be ram|encrypted|lossy, got {other:?}"),
            ));
        }
    }
    if !(1..=720).contains(&cfg.vault_ttl_hours) {
        return Err(ApiError::new(
            400,
            "vault_ttl_hours must be between 1 and 720",
        ));
    }
    if cfg.label_style != "masked" && cfg.label_style != "generic" {
        return Err(ApiError::new(400, "label_style must be masked|generic"));
    }
    for (id, over) in &cfg.overrides {
        if id.trim().is_empty() || id.len() > 128 {
            return Err(ApiError::new(400, "override key id is empty or too long"));
        }
        if let Some(mode) = &over.mode {
            if !MODES.contains(&mode.as_str()) {
                return Err(ApiError::new(
                    400,
                    format!("override mode for {id} must be one of {}", MODES.join("|")),
                ));
            }
        }
    }
    Ok(())
}

/// The config adopted when a present document cannot be trusted
/// (corrupt, semantically invalid, unreadable): masking on, block
/// mode. A present-but-invalid document must never fall back to
/// the disabled fresh-install default (ERIS1-02).
fn fail_closed_config() -> SecretRedactionConfig {
    SecretRedactionConfig {
        enabled: true,
        mode: "block".into(),
        ..SecretRedactionConfig::default()
    }
}

/// Owner validation for a restored `secret-redaction.json`
/// document: parse plus the same semantic checks a panel save
/// runs, so backup restore cannot install a config the owner
/// would refuse (bogus mode/storage/ttl/label/override).
pub fn validate_config_document(text: &str) -> Result<(), String> {
    let cfg = parse_config_document(text)?;
    validate(&cfg).map_err(|e| e.message)
}

/// Parse a persisted config document. The document must be a JSON
/// object: serde's derived struct deserializer also accepts a JSON
/// sequence in field order, so `[]` would silently become the
/// all-defaults (masking off) config and `[true, "block", ...]`
/// would set fields positionally. Non-object shapes (array, null,
/// string, number, bool) are corrupt documents, never configs.
fn parse_config_document(text: &str) -> Result<SecretRedactionConfig, String> {
    let document: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if !document.is_object() {
        return Err(format!("{FILE_NAME} must be a JSON object"));
    }
    serde_json::from_value(document).map_err(|e| e.to_string())
}

/// Persisted config + counters. In-memory copy is authoritative while the
/// process runs; every mutation writes through `write_secret_file` (0600,
/// atomic) so a restart keeps the operator's settings and counters.
pub struct SecretRedactionStore {
    config: RwLock<SecretRedactionConfig>,
    path: PathBuf,
    health: crate::StoreHealth,
    vault: std::sync::Mutex<PersistentVault>,
    /// Single-flight gate for vault passphrase derivations (unlock and
    /// rekey). The vault mutex already serializes the PBKDF2 work to
    /// one derivation at a time, but without admission control every
    /// excess request queues on that mutex inside its async handler,
    /// blocking a runtime worker for as long as the queue takes to
    /// drain — a hijacked session could stall the gateway by fanning
    /// out rekeys (two derivations each). Excess now gets 429 at once,
    /// like the shared verify cap on login/settings/change-password.
    vault_kdf_in_flight: std::sync::atomic::AtomicBool,
}

/// Releases the vault KDF single-flight gate on drop, panic included.
struct VaultKdfGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for VaultKdfGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

impl SecretRedactionStore {
    pub fn new(data_dir: &std::path::Path) -> Self {
        Self::with_key_material(data_dir, key_material_from_env())
    }

    fn with_key_material(data_dir: &std::path::Path, material: Option<KeyMaterial>) -> Self {
        let path = data_dir.join(FILE_NAME);
        // A present non-object document (`[]`, `null`, ...) must
        // fail closed write-blocked like reload, not be adopted
        // as the all-defaults config by serde's sequence form
        // (see parse_config_document) nor quarantined away.
        let non_object = crate::read_regular_file_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|document| !document.is_object());
        let (loaded, mut load_error, mut write_blocked) = if non_object {
            (
                None,
                Some(format!("{FILE_NAME} must be a JSON object; writes blocked")),
                true,
            )
        } else {
            crate::load_json_or_quarantine::<SecretRedactionConfig>(&path)
        };
        let mut config = match loaded {
            Some(c) => match validate(&c) {
                Ok(()) => c,
                Err(e) => {
                    // Parseable but semantically invalid (bogus
                    // mode/storage/ttl/label/override) is not a
                    // fresh install: falling back to the disabled
                    // default silently turned masking off
                    // (ERIS1-02). Fail closed like corrupt JSON,
                    // and write-block: the invalid document is
                    // still on disk, so a later persist must not
                    // silently overwrite it.
                    tracing::error!(error = %e.message,
                        "secret-redaction config invalid; failing closed (block mode)");
                    load_error = Some(format!(
                        "{FILE_NAME} is invalid ({}); writes blocked",
                        e.message
                    ));
                    write_blocked = true;
                    fail_closed_config()
                }
            },
            None if load_error.is_some() => {
                // Corrupt redaction config must not silently turn masking
                // off: block secret-bearing requests until repaired.
                tracing::error!(error = ?load_error,
                    "secret-redaction config corrupt; failing closed (block mode)");
                fail_closed_config()
            }
            None => SecretRedactionConfig::default(),
        };
        let migrate = !config.restore_tool_args_migrated;
        if migrate {
            config.restore_tool_args = true;
            config.restore_tool_args_migrated = true;
        }
        let store = Self {
            config: RwLock::new(config),
            path,
            health: crate::StoreHealth::new(load_error, write_blocked),
            vault: std::sync::Mutex::new(PersistentVault::open(data_dir, material)),
            vault_kdf_in_flight: std::sync::atomic::AtomicBool::new(false),
        };
        if migrate && !crate::read_only_mode() {
            // Best effort at boot: a read-only data dir must not stop
            // the gateway; the next explicit save surfaces the error.
            if let Err(e) = store.persist(&store.get()) {
                tracing::warn!(error = %e, "failed to persist secret-redaction config migration");
            }
        }
        store
    }

    /// Config document plus the server-owned `vault` status object.
    pub fn document(&self) -> Value {
        let cfg = self.get();
        let mut doc = serde_json::to_value(&cfg).unwrap_or_else(|_| json!({}));
        if let Value::Object(object) = &mut doc {
            let vault = self.vault.lock().unwrap_or_else(|e| e.into_inner());
            object.insert("vault".into(), vault.status(cfg.vault_ttl_hours));
        }
        doc
    }

    pub fn reload(&self) {
        // Gated adoption (Eli BLOCK7): reentrant from the
        // restore reload, and no caller may swap the live
        // config across a gated section.
        let _writer_gate = crate::server::backup::restore_writer_gate();
        // Adoption is validated exactly like boot (ERIS1-02): a
        // present document that is corrupt, semantically invalid,
        // or unreadable fails closed instead of being adopted
        // verbatim or leaving a weaker live config in place. Only
        // a missing document is the fresh-install default. Like
        // the sibling stores, an unusable document also
        // write-blocks: it is still on disk unquarantined, so a
        // later persist (panel save, detection counters) must not
        // silently overwrite it; a valid or missing document
        // clears the block.
        let adopted = match crate::read_regular_file_to_string(&self.path) {
            Ok(text) => match parse_config_document(&text) {
                Ok(mut value) => match validate(&value) {
                    Ok(()) => {
                        if !value.restore_tool_args_migrated {
                            value.restore_tool_args = true;
                            value.restore_tool_args_migrated = true;
                        }
                        self.health.clear_after_reload();
                        value
                    }
                    Err(e) => {
                        tracing::error!(error = %e.message,
                            "secret-redaction config invalid on reload; failing closed (block mode)");
                        self.health.block_after_reload(format!(
                            "{FILE_NAME} is invalid ({}); writes blocked",
                            e.message
                        ));
                        fail_closed_config()
                    }
                },
                Err(e) => {
                    tracing::error!(error = %e,
                        "secret-redaction config corrupt on reload; failing closed (block mode)");
                    self.health.block_after_reload(format!(
                        "{FILE_NAME} is corrupt ({e}); writes blocked"
                    ));
                    fail_closed_config()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.health.clear_after_reload();
                Default::default()
            }
            Err(e) => {
                tracing::error!(error = %e,
                    "secret-redaction config unreadable on reload; failing closed (block mode)");
                self.health.block_after_reload(format!(
                    "{FILE_NAME} cannot be read ({e}); writes blocked"
                ));
                fail_closed_config()
            }
        };
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = adopted;
    }

    pub fn get(&self) -> SecretRedactionConfig {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn persist(&self, cfg: &SecretRedactionConfig) -> Result<(), ApiError> {
        // Health gate at the choke point: a document that was
        // corrupt/non-object/invalid/unreadable at boot or reload
        // is write-blocked, so no caller (panel save, detection
        // counters, boot migration) overwrites the unquarantined
        // original. The unknown-field guard below cannot see
        // those shapes (it reports nothing for non-objects).
        self.health
            .check_persist("secret-redaction config store is read-only")
            .map_err(|e| ApiError::new(500, format!("persist blocked: {e}")))?;
        // Unknown/future fields on disk (top level, inside
        // `categories`, or inside a per-key override) would be
        // dropped by this typed rewrite; refuse instead, like the
        // sibling stores (GAP6 G2). The API-only `vault` status
        // object is not a persisted field, so it is not known
        // here. Callers persist before publishing (replace) or
        // treat counters/migration as best effort, so a refusal
        // leaves the file byte-identical and memory unpublished.
        const KNOWN: &[&str] = &[
            "enabled",
            "mode",
            "storage",
            "vault_ttl_hours",
            "label_style",
            "categories",
            "restore_tool_args",
            "restore_tool_args_migrated",
            "counters",
            "overrides",
        ];
        let unknown = crate::unknown_object_fields(&self.path, |document, report| {
            crate::report_unknown_keys(document, "", KNOWN, &mut *report);
            if let Some(categories) = document.get("categories").and_then(|v| v.as_object()) {
                crate::report_unknown_keys(
                    categories,
                    "categories",
                    &["provider_keys", "generic", "passwords", "pii"],
                    &mut *report,
                );
            }
            if let Some(overrides) = document.get("overrides").and_then(|v| v.as_object()) {
                for entry in overrides.values() {
                    if let Some(entry) = entry.as_object() {
                        crate::report_unknown_keys(
                            entry,
                            "overrides",
                            &["enabled", "mode"],
                            &mut *report,
                        );
                    }
                }
            }
        });
        if !unknown.is_empty() {
            return Err(ApiError::new(
                500,
                crate::unknown_fields_persist_error(FILE_NAME, &unknown),
            ));
        }
        crate::write_secret_file(
            &self.path,
            &serde_json::to_string_pretty(cfg).unwrap_or_default(),
        )
        .map_err(|e| {
            tracing::warn!(path = %self.path.display(), error = %e,
                "failed to persist secret-redaction config");
            ApiError::new(
                500,
                format!("failed to persist secret-redaction config: {e}"),
            )
        })
    }

    /// Replace the operator-editable fields; counters are server-owned and
    /// survive a PUT (a panel save must not zero the detection history).
    #[allow(clippy::result_large_err)]
    pub fn replace(&self, mut incoming: SecretRedactionConfig,) -> Result<SecretRedactionConfig, ApiError> {
        validate(&incoming)?;
        // An explicit save is a choice: never re-migrate it back on.
        incoming.restore_tool_args_migrated = true;
        // Writer gate before every check that reads live state
        // (Eli BLOCK7): the vault-unlocked and current-storage
        // checks must describe the restored config, not a
        // pre-restore snapshot a restore then replaces.
        let _writer_gate = crate::server::backup::restore_writer_gate();
        // Only *switching into* encrypted storage needs an unlocked
        // vault. If encrypted is already the saved storage (e.g. a
        // restart locked the vault), unrelated edits must still save:
        // masking stays fail-closed while locked, so allowing the edit
        // exposes nothing new.
        if incoming.storage == "encrypted" && self.get().storage != "encrypted" {
            let vault = self.vault.lock().unwrap_or_else(|e| e.into_inner());
            if !vault.is_unlocked() {
                return Err(ApiError::new(
                    422,
                    vault.error.clone().unwrap_or_else(|| {
                        "storage \"encrypted\" needs an unlocked vault: enter the vault passphrase in settings, or set a vault key in the gateway process environment and restart; the key is never stored beside the vault".into()
                    }),
                ));
            }
        }
        // Gate held across mutate+persist (above): a save racing
        // a restore + reload lands on the restored config, not
        // resurrecting the pre-restore document over it.
        let mut guard = self.config.write().unwrap_or_else(|e| e.into_inner());
        incoming.counters = guard.counters.clone();
        // Persist before publishing: a save that only lives in memory
        // must not report success and then vanish on restart.
        self.persist(&incoming)?;
        *guard = incoming.clone();
        Ok(incoming)
    }

    /// Admit one vault passphrase derivation; None when one is already
    /// running. Saturation is not a verdict: the caller answers 429
    /// and no failed guess is recorded for a passphrase never checked.
    fn try_begin_vault_kdf(&self) -> Option<VaultKdfGuard<'_>> {
        self.vault_kdf_in_flight
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::Acquire,
                std::sync::atomic::Ordering::Relaxed,
            )
            .ok()
            .map(|_| VaultKdfGuard(&self.vault_kdf_in_flight))
    }

    /// Unlock (or first-time create) the persistent vault with a
    /// passphrase entered in settings. The derived key stays in memory
    /// only; a restart locks the vault again.
    #[allow(clippy::result_large_err, reason = "ApiError is the shared handler error type")]
    pub fn unlock_vault(&self, mut passphrase: String) -> Result<(), ApiError> {
        // Single-flight first: excess attempts refuse at once
        // instead of queueing on the writer gate / vault mutex.
        let Some(kdf) = self.try_begin_vault_kdf() else {
            unsafe { passphrase.as_bytes_mut().fill(0) };
            return Err(ApiError::new(
                429,
                "a vault passphrase check is already running; try again shortly",
            ));
        };
        self.unlock_vault_admitted(passphrase, kdf)
    }

    /// Unlock with the KDF slot already held. The HTTP handler
    /// acquires the slot before `writer_with_proof` (which blocks
    /// on the writer gate), so excess requests 429 at once
    /// instead of queueing unbounded on the gate mutex inside
    /// their async handlers, never reaching this admission check.
    /// The guard rides by value so the slot is held across the
    /// gate wait and the derivation, and released on every exit
    /// (stale proof included: the uncalled closure drops it).
    #[allow(clippy::result_large_err, reason = "ApiError is the shared handler error type")]
    fn unlock_vault_admitted(
        &self,
        passphrase: String,
        _kdf: VaultKdfGuard<'_>,
    ) -> Result<(), ApiError> {
        // Writer gate (Eli BLOCK7): unlock/rekey/lock are vault
        // writers and must serialize with restore and with the
        // password-change force-lock composite; the handler
        // additionally rechecks the session proof inside the
        // gate so a stale session cannot re-unlock after a
        // force-lock that landed while it waited.
        let _writer_gate = crate::server::backup::restore_writer_gate();
        self.vault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unlock_with_passphrase(passphrase)
    }

    /// Rotate the vault passphrase (rekey): verify current, re-seal
    /// under a fresh salt/key derived from the new passphrase.
    #[allow(clippy::result_large_err, reason = "ApiError is the shared handler error type")]
    pub fn rekey_vault(&self, mut current: String, mut new: String) -> Result<(), ApiError> {
        let Some(kdf) = self.try_begin_vault_kdf() else {
            unsafe {
                current.as_bytes_mut().fill(0);
                new.as_bytes_mut().fill(0);
            }
            return Err(ApiError::new(
                429,
                "a vault passphrase check is already running; try again shortly",
            ));
        };
        self.rekey_vault_admitted(current, new, kdf)
    }

    /// Rekey with the KDF slot already held; see
    /// `unlock_vault_admitted` for why the handler acquires it
    /// before the blocking writer gate.
    #[allow(clippy::result_large_err, reason = "ApiError is the shared handler error type")]
    fn rekey_vault_admitted(
        &self,
        current: String,
        new: String,
        _kdf: VaultKdfGuard<'_>,
    ) -> Result<(), ApiError> {
        let _writer_gate = crate::server::backup::restore_writer_gate();
        self.vault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rekey(current, new)
    }

    /// Force-lock on dashboard password change, whatever unlocked it:
    /// rotating the admin password is the recovery move for a leaked
    /// session, and an unlocked vault must not ride through it.
    pub fn lock_vault_forced(&self) {
        // Gated (reentrant from restore reload / the password-
        // change composite, which already hold the gate).
        let _writer_gate = crate::server::backup::restore_writer_gate();
        self.vault.lock().unwrap_or_else(|e| e.into_inner()).lock_forced();
    }

    /// Lock a settings-unlocked vault, wiping the in-memory key.
    pub fn lock_vault(&self) -> Result<(), ApiError> {
        let _writer_gate = crate::server::backup::restore_writer_gate();
        self.vault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .lock()
    }

    fn record_detections(&self, types: &[String]) {
        if types.is_empty() {
            return;
        }
        // Writer gate across counter increment + persist: without
        // it a detection during restore + reload persisted the
        // whole pre-restore config over the restored document
        // (or was silently overwritten by the reload).
        let _writer_gate = crate::server::backup::restore_writer_gate();
        let mut guard = self.config.write().unwrap_or_else(|e| e.into_inner());
        for t in types {
            *guard.counters.entry(t.clone()).or_insert(0) += 1;
        }
        // Counters are best-effort history; never fail a request on them.
        if let Err(e) = self.persist(&guard) {
            tracing::warn!(error = %e, "failed to persist secret-redaction counters");
        }
    }

    /// Effective (enabled, mode) for one requester key id, if any.
    fn effective(&self, key_id: Option<&str>) -> (SecretRedactionConfig, bool, String) {
        let cfg = self.get();
        let mut enabled = cfg.enabled;
        let mut mode = cfg.mode.clone();
        if let Some(over) = key_id.and_then(|id| cfg.overrides.get(id)) {
            if let Some(e) = over.enabled {
                enabled = e;
            }
            if let Some(m) = &over.mode {
                mode = m.clone();
            }
        }
        (cfg, enabled, mode)
    }
}

// ── persistent encrypted vault ──────────────────────────────────────────────

pub const VAULT_FILE_NAME: &str = "secret-redaction-vault.json";
pub const VAULT_PASSPHRASE_ENV: &str = "OMNIROUTE_REDACTION_VAULT_PASSPHRASE";
pub const VAULT_KEY_ENV: &str = "OMNIROUTE_REDACTION_VAULT_KEY";
const VAULT_MAX_ENTRIES: usize = 512;
const VAULT_MAX_SECRET_BYTES: usize = 16 * 1024;
const VAULT_PBKDF2_ITERATIONS: u32 = 600_000;
const VAULT_AAD: &[u8] = b"omniroute-redaction-vault:v1";

/// Operator-supplied vault key material from the process environment.
/// The settings passphrase path derives the same way but keeps the key
/// in memory only; neither is ever read from the data dir, so the key
/// cannot end up stored beside the vault it opens.
enum KeyMaterial {
    Passphrase(String),
    RawKey(String),
}

fn key_material_from_env() -> Option<KeyMaterial> {
    let key = std::env::var(VAULT_KEY_ENV).ok().filter(|v| !v.is_empty());
    let pass = std::env::var(VAULT_PASSPHRASE_ENV)
        .ok()
        .filter(|v| !v.is_empty());
    match (key, pass) {
        (Some(k), Some(_)) => {
            tracing::warn!(
                "{VAULT_KEY_ENV} and {VAULT_PASSPHRASE_ENV} are both set; using {VAULT_KEY_ENV}"
            );
            Some(KeyMaterial::RawKey(k))
        }
        (Some(k), None) => Some(KeyMaterial::RawKey(k)),
        (None, Some(p)) => Some(KeyMaterial::Passphrase(p)),
        (None, None) => None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VaultEntry {
    label: String,
    secret: String,
    kind: String,
    /// Dashboard API-key id that minted the entry; "" when the request
    /// carried no identified key (single-operator gateway).
    owner: String,
    expires_at: u64,
}

#[derive(Serialize, Deserialize)]
struct VaultFile {
    version: u32,
    /// Present only for passphrase-derived keys; the salt is not secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kdf: Option<VaultKdf>,
    nonce: String,
    ciphertext: String,
}

#[derive(Serialize, Deserialize)]
struct VaultKdf {
    algo: String,
    salt: String,
    iterations: u32,
}

enum VaultState {
    Unconfigured,
    Locked,
    Unlocked {
        key: [u8; 32],
        kdf: Option<(Vec<u8>, u32)>,
        entries: Vec<VaultEntry>,
    },
}

struct PersistentVault {
    path: PathBuf,
    /// "passphrase" | "key" (environment) | "settings" (entered in the
    /// dashboard, memory only) | None.
    key_source: Option<&'static str>,
    state: VaultState,
    error: Option<String>,
    vault_exists: bool,
    /// Some(true) passphrase vault, Some(false) raw-key vault,
    /// None no vault file yet.
    file_is_passphrase: Option<bool>,
    corrupt: bool,
    /// Vault file exists but could not be read; a passphrase cannot
    /// unlock it until the read problem is fixed.
    unreadable: bool,
    failed_unlocks: u32,
    unlock_locked_until: u64,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn random_bytes<const N: usize>() -> [u8; N] {
    use ring::rand::SecureRandom;
    let mut buf = [0u8; N];
    ring::rand::SystemRandom::new()
        .fill(&mut buf)
        .expect("system RNG available");
    buf
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn unb64(text: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(text))
        .ok()
}

fn parse_raw_key(text: &str) -> Option<[u8; 32]> {
    let text = text.trim();
    let bytes = if text.len() == 64 && text.chars().all(|c| c.is_ascii_hexdigit()) {
        (0..32)
            .map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok())
            .collect::<Option<Vec<u8>>>()?
    } else {
        unb64(text)?
    };
    bytes.try_into().ok()
}

fn derive_key(passphrase: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut key = [0u8; 32];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        std::num::NonZeroU32::new(iterations).expect("iterations non-zero"),
        salt,
        passphrase.as_bytes(),
        &mut key,
    );
    key
}

fn seal(key: &[u8; 32], plaintext: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let nonce = random_bytes::<12>();
    let unbound = ring::aead::UnboundKey::new(&ring::aead::CHACHA20_POLY1305, key)
        .expect("32-byte key");
    let sealing = ring::aead::LessSafeKey::new(unbound);
    let mut buf = plaintext.to_vec();
    sealing
        .seal_in_place_append_tag(
            ring::aead::Nonce::assume_unique_for_key(nonce),
            ring::aead::Aad::from(VAULT_AAD),
            &mut buf,
        )
        .expect("sealing cannot fail with a valid key");
    (nonce.to_vec(), buf)
}

fn open_sealed(key: &[u8; 32], nonce: &[u8], ciphertext: &[u8]) -> Option<Vec<u8>> {
    let nonce: [u8; 12] = nonce.try_into().ok()?;
    let unbound = ring::aead::UnboundKey::new(&ring::aead::CHACHA20_POLY1305, key).ok()?;
    let opening = ring::aead::LessSafeKey::new(unbound);
    let mut buf = ciphertext.to_vec();
    let plain = opening
        .open_in_place(
            ring::aead::Nonce::assume_unique_for_key(nonce),
            ring::aead::Aad::from(VAULT_AAD),
            &mut buf,
        )
        .ok()?;
    Some(plain.to_vec())
}

impl PersistentVault {
    fn open(data_dir: &std::path::Path, material: Option<KeyMaterial>) -> Self {
        let path = data_dir.join(VAULT_FILE_NAME);
        // Bounded by construction (512 entries × 16 KiB secrets, base64);
        // anything larger is not a vault this gateway wrote.
        let oversized = std::fs::metadata(&path).is_ok_and(|m| m.len() > 16 * 1024 * 1024);
        let (file, corrupt, read_error): (Option<VaultFile>, bool, Option<String>) =
            match crate::read_regular_file_to_string(&path) {
                Ok(text) => match serde_json::from_str::<VaultFile>(&text) {
                    Ok(f) if !oversized && f.version == 1 => (Some(f), false, None),
                    _ => (None, true, None),
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, false, None),
                Err(e) => (None, false, Some(format!("redaction vault file cannot be read: {e}")),),
            };
        let mut vault = Self {
            vault_exists: file.is_some() || corrupt || read_error.is_some(),
            file_is_passphrase: file.as_ref().map(|f| f.kdf.is_some()),
            corrupt,
            unreadable: read_error.is_some(),
            path,
            key_source: None,
            state: VaultState::Unconfigured,
            error: None,
            failed_unlocks: 0,
            unlock_locked_until: 0,
        };
        if corrupt {
            vault.state = VaultState::Locked;
            vault.error = Some(
                "redaction vault file is corrupt; it will not be overwritten — delete it to start fresh"
                    .into(),
            );
            vault.warn_locked();
            return vault;
        }
        if let Some(error) = read_error {
            vault.state = VaultState::Locked;
            vault.error = Some(error);
            vault.warn_locked();
            return vault;
        }
        let Some(material) = material else {
            vault.error = file.as_ref().map(|f| {
                if f.kdf.is_some() {
                    "a redaction vault file exists but no key is configured; enter its passphrase in settings to unlock it".into()
                } else {
                    format!(
                        "a redaction vault file exists but no key is configured; it was created with a raw key, so set {VAULT_KEY_ENV} in the gateway environment"
                    )
                }
            });
            return vault;
        };
        let (key_source, key, kdf) = match &material {
            KeyMaterial::RawKey(text) => {
                if file.as_ref().is_some_and(|f| f.kdf.is_some()) {
                    return vault.locked_with(
                        Some("key"),
                        format!(
                            "this vault was created with a passphrase; {VAULT_KEY_ENV} cannot open it — enter the passphrase in settings or set {VAULT_PASSPHRASE_ENV} instead"
                        ),
                    );
                }
                match parse_raw_key(text) {
                    Some(key) => ("key", key, None),
                    None => {
                        return vault.locked_with(
                            Some("key"),
                            format!(
                                "{VAULT_KEY_ENV} must be base64 or hex encoding of exactly 32 bytes"
                            ),
                        )
                    }
                }
            }
            KeyMaterial::Passphrase(pass) => {
                if file.as_ref().is_some_and(|f| f.kdf.is_none()) {
                    return vault.locked_with(
                        Some("passphrase"),
                        format!(
                            "this vault was created with a raw key; {VAULT_PASSPHRASE_ENV} cannot open it — set {VAULT_KEY_ENV} instead"
                        ),
                    );
                }
                let (salt, iterations) = match file.as_ref().and_then(|f| f.kdf.as_ref()) {
                    Some(kdf) => match unb64(&kdf.salt) {
                        Some(salt)
                            if (8..=64).contains(&salt.len())
                                && (1..=5_000_000).contains(&kdf.iterations) =>
                        {
                            (salt, kdf.iterations)
                        }
                        _ => {
                            return vault.locked_with(
                                Some("passphrase"),
                                "redaction vault KDF header is corrupt; it will not be overwritten — delete the vault file to start fresh".into(),
                            )
                        }
                    },
                    None => (random_bytes::<16>().to_vec(), VAULT_PBKDF2_ITERATIONS),
                };
                let key = derive_key(pass, &salt, iterations);
                ("passphrase", key, Some((salt, iterations)))
            }
        };
        let entries = match &file {
            None => Vec::new(),
            Some(f) => {
                let opened = unb64(&f.nonce)
                    .zip(unb64(&f.ciphertext))
                    .and_then(|(nonce, ct)| open_sealed(&key, &nonce, &ct))
                    .and_then(|plain| serde_json::from_slice::<Vec<VaultEntry>>(&plain).ok());
                match opened {
                    Some(entries) => entries,
                    None => {
                        return vault.locked_with(
                            Some(key_source),
                            "redaction vault cannot be decrypted: wrong key/passphrase, or the file was tampered with. Stored entries are unrecoverable without the original key; delete the vault file to start fresh".into(),
                        )
                    }
                }
            }
        };
        vault.key_source = Some(key_source);
        vault.state = VaultState::Unlocked { key, kdf, entries };
        vault
    }

    /// Hex/base64 spellings of the unlocked vault key, for exact
    /// seeding: a model echoing either form must meet a label.
    fn key_encodings(&self) -> Vec<String> {
        match &self.state {
            VaultState::Unlocked { key, .. } => {
                use base64::Engine;
                vec![
                    key.iter().map(|byte| format!("{byte:02x}")).collect(),
                    base64::engine::general_purpose::STANDARD.encode(key),
                ]
            }
            _ => Vec::new(),
        }
    }

    fn warn_locked(&self) {
        if let Some(error) = &self.error {
            tracing::warn!(path = %self.path.display(), "secret-redaction vault locked: {error}");
        }
    }

    fn locked_with(mut self, key_source: Option<&'static str>, error: String) -> Self {
        self.key_source = key_source;
        self.state = VaultState::Locked;
        self.error = Some(error);
        self.warn_locked();
        self
    }

    /// Whether entering a passphrase in settings can create or unlock
    /// the vault right now (not for raw-key or corrupt vaults, and not
    /// while already unlocked).
    fn needs_passphrase(&self) -> bool {
        !self.is_unlocked()
            && !self.corrupt
            && !self.unreadable
            && self.file_is_passphrase != Some(false)
    }

    /// Create or unlock the vault with a settings-entered passphrase.
    /// The passphrase is consumed and wiped; only the derived key is
    /// kept, in memory. Repeated wrong passphrases throttle.
    fn unlock_with_passphrase(&mut self, mut passphrase: String) -> Result<(), ApiError> {
        let result = self.unlock_inner(&passphrase);
        // Best-effort wipe of our copy; the request body bytes are the
        // caller's and are dropped with the handler.
        unsafe { passphrase.as_bytes_mut().fill(0) };
        result
    }

    fn unlock_inner(&mut self, passphrase: &str) -> Result<(), ApiError> {
        if self.is_unlocked() {
            return Err(ApiError::new(409, "the redaction vault is already unlocked",));
        }
        if self.corrupt {
            return Err(ApiError::new(
                422,
                self.error.clone().unwrap_or_else(|| "redaction vault file is corrupt".into()),
            ));
        }
        let now = now_secs();
        if now < self.unlock_locked_until {
            return Err(ApiError::new(
                429,
                "too many wrong vault passphrases; wait a minute and try again",
            ));
        }
        if passphrase.is_empty() || passphrase.len() > 1024 {
            return Err(ApiError::new(400, "vault passphrase must be 1 to 1024 characters",));
        }
        // Re-read the file: it is the truth about what kind of vault
        // this is, whatever state we cached at startup.
        let file: Option<VaultFile> = match crate::read_regular_file_to_string(&self.path) {
            Ok(text) => match serde_json::from_str::<VaultFile>(&text) {
                Ok(f) if f.version == 1 => Some(f),
                _ => {
                    self.corrupt = true;
                    self.vault_exists = true;
                    self.state = VaultState::Locked;
                    self.error = Some(
                        "redaction vault file is corrupt; it will not be overwritten — delete it to start fresh".into(),
                    );
                    return Err(ApiError::new(422, self.error.clone().unwrap()));
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                self.unreadable = true;
                self.vault_exists = true;
                self.error = Some(format!("redaction vault file cannot be read: {e}"));
                return Err(ApiError::new(500, self.error.clone().unwrap()));
            }
        };
        self.unreadable = false;
        let Some(file) = file else {
            // First enable: this passphrase becomes the vault passphrase.
            if passphrase.chars().count() < 8 {
                return Err(ApiError::new(
                    400,
                    "vault passphrase must be at least 8 characters",
                ));
            }
            let salt = random_bytes::<16>().to_vec();
            let key = derive_key(passphrase, &salt, VAULT_PBKDF2_ITERATIONS);
            self.state = VaultState::Unlocked {
                key,
                kdf: Some((salt, VAULT_PBKDF2_ITERATIONS)),
                entries: Vec::new(),
            };
            self.key_source = Some("settings");
            self.error = None;
            self.vault_exists = true;
            self.file_is_passphrase = Some(true);
            self.failed_unlocks = 0;
            if let Err(e) = self.persist() {
                self.state = VaultState::Locked;
                self.key_source = None;
                // Roll the existence flags back too: no file was
                // created, so status must not claim one exists.
                self.vault_exists = false;
                self.file_is_passphrase = None;
                self.error = Some(format!("could not create the redaction vault file: {e}"));
                return Err(ApiError::new(500, self.error.clone().unwrap()));
            }
            return Ok(());
        };
        self.vault_exists = true;
        self.file_is_passphrase = Some(file.kdf.is_some());
        let Some(kdf) = &file.kdf else {
            return Err(ApiError::new(
                422,
                format!(
                    "this vault was created with a raw key; a passphrase cannot open it — set {VAULT_KEY_ENV} in the gateway environment instead"
                ),
            ));
        };
        let (salt, iterations) = match unb64(&kdf.salt) {
            Some(salt)
                if (8..=64).contains(&salt.len()) && (1..=5_000_000).contains(&kdf.iterations) =>
            {
                (salt, kdf.iterations)
            }
            _ => {
                self.corrupt = true;
                self.state = VaultState::Locked;
                self.error = Some(
                    "redaction vault KDF header is corrupt; it will not be overwritten — delete the vault file to start fresh".into(),
                );
                return Err(ApiError::new(422, self.error.clone().unwrap()));
            }
        };
        let key = derive_key(passphrase, &salt, iterations);
        let opened = unb64(&file.nonce)
            .zip(unb64(&file.ciphertext))
            .and_then(|(nonce, ct)| open_sealed(&key, &nonce, &ct))
            .and_then(|plain| serde_json::from_slice::<Vec<VaultEntry>>(&plain).ok());
        match opened {
            Some(entries) => {
                self.state = VaultState::Unlocked {
                    key,
                    kdf: Some((salt, iterations)),
                    entries,
                };
                self.key_source = Some("settings");
                self.error = None;
                self.failed_unlocks = 0;
                Ok(())
            }
            None => {
                self.record_failed_passphrase(now);
                self.state = VaultState::Locked;
                Err(ApiError::new(401, "wrong vault passphrase"))
            }
        }
    }

    /// One wrong-passphrase verdict, shared by unlock and rekey: both
    /// verify the same passphrase, so both feed the same throttle —
    /// otherwise rekey is an unthrottled guessing oracle around the
    /// unlock limit. Five failures lock passphrase entry for a minute.
    fn record_failed_passphrase(&mut self, now: u64) {
        self.failed_unlocks += 1;
        if self.failed_unlocks >= 5 {
            self.unlock_locked_until = now + 60;
            self.failed_unlocks = 0;
        }
    }

    /// Lock a settings-unlocked vault. Environment-unlocked vaults can
    /// only be locked by restarting without the environment key.
    fn lock(&mut self) -> Result<(), ApiError> {
        match &mut self.state {
            VaultState::Unlocked { key, .. } => {
                if self.key_source != Some("settings") {
                    return Err(ApiError::new(
                        409,
                        "this vault was unlocked from the gateway environment; restart without the environment key to lock it",
                    ));
                }
                key.fill(0);
                self.state = VaultState::Locked;
                self.key_source = None;
                self.error = Some(
                    "vault locked; enter its passphrase in settings to unlock it".into()
                );
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn lock_forced(&mut self) {
        if let VaultState::Unlocked { key, .. } = &mut self.state {
            key.fill(0);
            self.state = VaultState::Locked;
            self.key_source = None;
            self.error = Some(
                "vault locked by a dashboard password change; unlock it again in settings (environment-key vaults need a restart)".into(),
            );
        }
    }

    fn rekey(&mut self, mut current: String, mut new: String) -> Result<(), ApiError> {
        let result = self.rekey_inner(&current, &new);
        unsafe {
            current.as_bytes_mut().fill(0);
            new.as_bytes_mut().fill(0);
        }
        result
    }

    fn rekey_inner(&mut self, current: &str, new: &str) -> Result<(), ApiError> {
        if new.chars().count() < 8 || new.len() > 1024 {
            return Err(ApiError::new(400, "new vault passphrase must be 8 to 1024 characters",));
        }
        let (old_key, old_kdf) = match &self.state {
            VaultState::Unlocked { key, kdf: Some(kdf), .. } => (*key, kdf.clone()),
            VaultState::Unlocked { .. } => {
                return Err(ApiError::new(
                    422,
                    "this vault uses a raw environment key; rotate it by changing the environment key and restarting",
                ))
            }
            _ => return Err(ApiError::new(409, "unlock the vault before rotating its passphrase")),
        };
        // Same throttle as unlock: rekey verifies the same passphrase,
        // so unlimited rekey guesses would bypass the unlock limit
        // (and each guess burns a full PBKDF2 derivation).
        let now = now_secs();
        if now < self.unlock_locked_until {
            return Err(ApiError::new(
                429,
                "too many wrong vault passphrases; wait a minute and try again",
            ));
        }
        // Verify the current passphrase actually derives the live key.
        // An over-long candidate cannot be the passphrase (unlock and
        // rekey both cap it at 1024) and must not reach the KDF.
        let derived = if current.len() <= 1024 {
            derive_key(current, &old_kdf.0, old_kdf.1)
        } else {
            [0u8; 32]
        };
        if !crate::constant_time_eq(
            &derived.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            &old_key.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        ) {
            self.record_failed_passphrase(now);
            return Err(ApiError::new(401, "current vault passphrase is wrong"));
        }
        self.failed_unlocks = 0;
        let salt = random_bytes::<16>().to_vec();
        let new_key = derive_key(new, &salt, VAULT_PBKDF2_ITERATIONS);
        if let VaultState::Unlocked { key, kdf, .. } = &mut self.state {
            *key = new_key;
            *kdf = Some((salt, VAULT_PBKDF2_ITERATIONS));
        }
        self.key_source = Some("settings");
        if let Err(e) = self.persist() {
            // Roll back to the old key so the on-disk vault (still
            // sealed under it) stays openable.
            if let VaultState::Unlocked { key, kdf, .. } = &mut self.state {
                *key = old_key;
                *kdf = Some(old_kdf);
            }
            return Err(ApiError::new(500, format!("could not persist rekeyed vault: {e}"),));
        }
        self.error = None;
        Ok(())
    }

    fn is_unlocked(&self) -> bool {
        matches!(self.state, VaultState::Unlocked { .. })
    }

    fn status(&self, ttl_hours: u64) -> Value {
        let entries = match &self.state {
            VaultState::Unlocked { entries, .. } => {
                let now = now_secs();
                json!(entries.iter().filter(|e| e.expires_at > now).count())
            }
            _ => Value::Null,
        };
        json!({
            "configured": self.key_source.is_some() || self.vault_exists,
            "key_source": self.key_source,
            "locked": !self.is_unlocked(),
            "vault_exists": self.vault_exists,
            "needs_passphrase": self.needs_passphrase(),
            "entries": entries,
            "ttl_hours": ttl_hours,
            "max_entries": VAULT_MAX_ENTRIES,
            "error": self.error,
        })
    }

    fn persist(&self) -> Result<(), String> {
        // Callers that create the file set vault_exists themselves;
        // this only seals.
        let VaultState::Unlocked { key, kdf, entries } = &self.state else {
            return Err("vault is locked".into());
        };
        let plain = serde_json::to_vec(entries).map_err(|e| e.to_string())?;
        let (nonce, ciphertext) = seal(key, &plain);
        let file = VaultFile {
            version: 1,
            kdf: kdf.as_ref().map(|(salt, iterations)| VaultKdf {
                algo: "pbkdf2-hmac-sha256".into(),
                salt: b64(salt),
                iterations: *iterations,
            }),
            nonce: b64(&nonce),
            ciphertext: b64(&ciphertext),
        };
        let text = serde_json::to_string(&file).map_err(|e| e.to_string())?;
        crate::write_secret_file(&self.path, &text).map_err(|e| e.to_string())
    }

    /// Unexpired entries for one owner, for seeding a request's restore
    /// set. `None` when locked/unconfigured — masking still proceeds,
    /// cross-request restore simply has nothing to restore from.
    fn snapshot(&mut self, owner: &str, now: u64) -> Option<Vec<(String, String)>> {
        let VaultState::Unlocked { entries, .. } = &mut self.state else {
            return None;
        };
        let before = entries.len();
        entries.retain(|e| e.expires_at > now);
        let pruned = entries.len() != before;
        let out: Vec<(String, String)> = entries
            .iter()
            .filter(|e| e.owner == owner)
            .map(|e| (e.label.clone(), e.secret.clone()))
            .collect();
        if pruned {
            // Expired secrets should leave the disk, not just
            // memory — but not across a gated section (Eli
            // BLOCK7): sealing while a restore/force-lock
            // composite runs could persist entries the
            // force-lock is about to wipe. Try-form: this is
            // the inference path and must not block on a
            // restore; the prune stays in memory and the next
            // gated persist seals it. Held-probe first so the
            // gated thread itself does not reenter.
            if !crate::server::backup::restore_writer_gate_held_by_other() {
                if let Some(_writer_gate) =
                    crate::server::backup::try_restore_writer_gate()
                {
                    if let Err(e) = self.persist() {
                        tracing::warn!(error = %e, "failed to persist pruned redaction vault");
                    }
                }
            }
        }
        Some(out)
    }

    /// Insert/refresh entries minted by one request and seal the vault.
    fn upsert(
        &mut self,
        owner: &str,
        minted: &[(String, String, String)],
        ttl_hours: u64,
        now: u64,
    ) -> Result<(), String> {
        // Try-gate across mutate+seal (Eli BLOCK7), held-probe
        // first as in `snapshot`: while a restore or the
        // password-change force-lock composite runs, minted
        // entries restore for this request only instead of
        // sealing across the force-lock. The vault mutex alone
        // already serializes against the lock itself; the gate
        // orders the seal against the whole composite.
        if crate::server::backup::restore_writer_gate_held_by_other() {
            return Err("vault persist deferred while a restore is applying".into());
        }
        let Some(_writer_gate) = crate::server::backup::try_restore_writer_gate()
        else {
            return Err("vault persist deferred while a restore is applying".into());
        };
        let VaultState::Unlocked { entries, .. } = &mut self.state else {
            return Err("vault is locked".into());
        };
        entries.retain(|e| e.expires_at > now);
        for (label, secret, kind) in minted {
            if secret.len() > VAULT_MAX_SECRET_BYTES {
                tracing::warn!(
                    kind = %kind,
                    "secret too large for the persistent vault; it stays restorable for this request only"
                );
                continue;
            }
            entries.retain(|e| !(e.owner == owner && e.label == *label));
            entries.push(VaultEntry {
                label: label.clone(),
                secret: secret.clone(),
                kind: kind.clone(),
                owner: owner.to_string(),
                expires_at: now + ttl_hours * 3600,
            });
        }
        while entries.len() > VAULT_MAX_ENTRIES {
            entries.remove(0);
        }
        self.persist()
    }
}

// ── detection catalogue ─────────────────────────────────────────────────────

struct Pattern {
    category: &'static str,
    /// Type label used in `[SECRET:<type>:n]` and the counters.
    kind: &'static str,
    regex: &'static str,
    /// Capture group holding the secret when the match has context around
    /// it (assignment, bearer, userinfo); 0 = the whole match.
    group: usize,
}

const PATTERNS: &[Pattern] = &[
    // PEM private keys first: the block contains base64 that other
    // patterns could partially match.
    Pattern {
        category: "provider_keys",
        kind: "private-key",
        regex: r"(?i)-{2,}[ \t]*BEGIN[\s\-_]+(?:[A-Z0-9]+[\s\-_]+)*?(?:PRIVATE|SECRET|API|ACCESS|ENCRYPTION|SIGNING)[\s\-_]+KEY(?:[\s\-_]+BLOCK)?(?:[ \t]*-{2,}|(?=[ \t]*\r?\n)|(?=[ \t]+[A-Za-z0-9+/=]{4,}))[\s\S]*?-{2,}[ \t]*END[\s\-_]+(?:[A-Z0-9]+[\s\-_]+)*?(?:PRIVATE|SECRET|API|ACCESS|ENCRYPTION|SIGNING)[\s\-_]+KEY(?:[\s\-_]+BLOCK)?(?:[ \t]*-{2,}|(?=[ \t]*\r?\n)|(?=\z))",
        group: 0,
    },
    Pattern {
        // Unterminated PEM (truncated paste): the BEGIN line plus
        // its armor header / base64 / checksum lines, body glued
        // to the header dashes or spaced in interior groups
        // included. A following prose line (spaces, lowercase
        // words, no digit/symbol) ends the block and survives.
        category: "provider_keys",
        kind: "private-key",
        regex: r"(?i)-{2,}[ \t]*BEGIN[\s\-_]+(?:[A-Z0-9]+[\s\-_]+)*?(?:PRIVATE|SECRET|API|ACCESS|ENCRYPTION|SIGNING)[\s\-_]+KEY(?:[\s\-_]+BLOCK)?(?:[ \t]*-{2,}|(?=[ \t]*\r?\n)|(?=[ \t]+[A-Za-z0-9+/=]{4,}))(?:[A-Za-z0-9+/=]{4,}(?:[ \t]+[A-Za-z0-9+/=]{2,})*|[ \t]+[A-Za-z0-9+/=]{6,}(?:[ \t]+[A-Za-z0-9+/=]{6,})+|[ \t]+[A-Za-z0-9+/=]{4,}(?:[ \t]+[A-Za-z0-9+/=]{4,}){2,}|(?=[ \t]+[A-Za-z0-9+/= \t]*[0-9+/=])[ \t]+[A-Za-z0-9+/=]{4,}(?:[ \t]+[A-Za-z0-9+/=]{2,})*|[ \t]+[A-Za-z0-9+/=]{8,})?(?:[ \t]*\r?\n(?:[ \t]*[A-Za-z][A-Za-z0-9-]*:[^\r\n]*|[ \t]*[A-Za-z0-9+/=]{4,}[ \t]*(?=\r?\n|\z)|[ \t]*[A-Za-z0-9+/=]{6,}(?:[ \t]+[A-Za-z0-9+/=]{6,})+[ \t]*(?=\r?\n|\z)|[ \t]*[A-Za-z0-9+/=]{4,}(?:[ \t]+[A-Za-z0-9+/=]{4,}){2,}[ \t]*(?=\r?\n|\z)|(?=[ \t]*[A-Za-z0-9+/= \t]*[0-9+/=])[ \t]*[A-Za-z0-9+/=]{4,}(?:[ \t]+[A-Za-z0-9+/=]{2,})+[ \t]*(?=\r?\n|\z)|[ \t]*=[A-Za-z0-9+/]{2,}[ \t]*(?=\r?\n|\z)|[ \t]*(?=\r?\n|\z)))*",
        group: 0,
    },
    Pattern {
        // Undashed header at line start (`BEGIN PRIVATE KEY`
        // then body lines): a body line is mandatory, so the
        // phrase alone in prose is not a key block.
        category: "provider_keys",
        kind: "private-key",
        regex: r"(?im)^[ \t]*BEGIN[\s\-_]+(?:[A-Z0-9]+[\s\-_]+)*?(?:PRIVATE|SECRET|API|ACCESS|ENCRYPTION|SIGNING)[\s\-_]+KEY(?:[\s\-_]+BLOCK)?[ \t]*(?:\r?\n(?:[ \t]*[A-Za-z][A-Za-z0-9-]*:[^\r\n]*|[ \t]*[A-Za-z0-9+/=]{4,}[ \t]*(?=\r?\n|\z)|[ \t]*[A-Za-z0-9+/=]{6,}(?:[ \t]+[A-Za-z0-9+/=]{6,})+[ \t]*(?=\r?\n|\z)|[ \t]*[A-Za-z0-9+/=]{4,}(?:[ \t]+[A-Za-z0-9+/=]{4,}){2,}[ \t]*(?=\r?\n|\z)|[ \t]*(?=\r?\n|\z)))+(?:\r?\n[ \t]*END[\s\-_]+(?:[A-Z0-9]+[\s\-_]+)*?(?:PRIVATE|SECRET|API|ACCESS|ENCRYPTION|SIGNING)[\s\-_]+KEY(?:[\s\-_]+BLOCK)?[ \t]*)?",
        group: 0,
    },
    Pattern {
        category: "provider_keys",
        kind: "omniroute",
        regex: r"\bsk-or-[0-9a-f]{16,}\b",
        group: 0,
    },
    Pattern {
        category: "provider_keys",
        kind: "anthropic",
        regex: r"\bsk-ant-[A-Za-z0-9_-]{20,}\b",
        group: 0,
    },
    Pattern {
        category: "provider_keys",
        kind: "openai",
        regex: r"\bsk-(?:proj-)?[A-Za-z0-9_-]{20,}\b",
        group: 0,
    },
    Pattern {
        category: "provider_keys",
        kind: "github",
        regex: r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{20,})\b",
        group: 0,
    },
    Pattern {
        category: "provider_keys",
        kind: "gitlab",
        regex: r"\bglpat-[A-Za-z0-9_-]{20,}\b",
        group: 0,
    },
    Pattern {
        category: "provider_keys",
        kind: "aws",
        regex: r"\bAKIA[0-9A-Z]{16}\b",
        group: 0,
    },
    Pattern {
        category: "provider_keys",
        kind: "google",
        regex: r"\bAIza[0-9A-Za-z_-]{35}\b",
        group: 0,
    },
    Pattern {
        category: "provider_keys",
        kind: "slack",
        regex: r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b",
        group: 0,
    },
    Pattern {
        category: "provider_keys",
        kind: "cloudflare",
        regex: r"\bcfat_[A-Za-z0-9_-]{20,}\b",
        group: 0,
    },
    Pattern {
        category: "provider_keys",
        kind: "stripe",
        regex: r"\b[sr]k_(?:live|test)_[A-Za-z0-9]{16,}\b",
        group: 0,
    },
    Pattern {
        category: "provider_keys",
        kind: "webhook",
        regex: r"\bwhsec_[A-Za-z0-9_-]{4,}",
        group: 0,
    },
    Pattern {
        category: "provider_keys",
        kind: "npm",
        regex: r"\bnpm_[A-Za-z0-9]{36}\b",
        group: 0,
    },
    Pattern {
        category: "provider_keys",
        kind: "huggingface",
        regex: r"\bhf_[A-Za-z0-9]{20,}\b",
        group: 0,
    },
    Pattern {
        // Dashboard session tokens: bearer-equivalent credentials.
        category: "generic",
        kind: "session",
        regex: r"\bsess_[0-9a-f]{32,}\b",
        group: 0,
    },
    Pattern {
        // OpenCode free-lane session ids (official shape): a live
        // session id is replayable lane identity.
        category: "generic",
        kind: "session",
        regex: r"\bses_[0-9a-f]{12}[0-9A-Za-z]{14}\b",
        group: 0,
    },
    Pattern {
        category: "generic",
        kind: "jwt",
        regex: r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b",
        group: 0,
    },
    Pattern {
        // Standard auth schemes only (Pedro 2026-12-24 simplify:
        // Bearer/Basic/Token/ApiKey/OAuth/OAuth2/Digest; exotic
        // schemes are covered by known-value exact masking when
        // the gateway holds the credential, not by spelling chase).
        // `Authorization: Token/ApiKey/Bearer/Basic/OAuth <credential>`, wrapper
        // spellings (`Bearer <…>`, `[…]`, `(…)`, `!…`) and
        // interior-delimiter suffixes (`Token abc!def`) included: in header context any following
        // token is the credential, short pure-alpha ones included.
        category: "generic",
        kind: "authorization",
        regex: r#"(?i)\bauthorization\s*[:=]\s*["'`]?(?:bearer|basic|token|apikey|api[-_ ]?key|oauth2?)(?:\s+|\s*[:=]\s*)["'`]?[<(\[{!#~]*["'`]?(?!(?:bearer|basic|token|apikey|api[-_ ]?key|oauth2?|digest)(?:\s|[\"'`]|:|=|$))([A-Za-z0-9_\-.~+/=:]{4,}(?:[!#$%^*?@][A-Za-z0-9_\-.~+/=:]+)*)"#,
        group: 1,
    },
    Pattern {
        // Digest response, with or without the Authorization
        // header name (`Digest response="<proof>"` bare): the
        // response hash is the credential material; the other
        // Digest parameters (nonce/qop) are not.
        category: "generic",
        kind: "authorization",
        regex: r#"(?i)(?:\bauthorization\s*[:=]\s*["'`]?)?\bdigest\b[^\r\n]*?\bresponse\s*=\s*["'`]?[<(\[{!#~]*["'`]?([A-Za-z0-9_\-.~+/=:]{4,}(?:[!#$%^*?@][A-Za-z0-9_\-.~+/=:]+)*)"#,
        group: 1,
    },
    Pattern {
        // Quoted scheme credential (`Bearer "abcdefghij"`,
        // backticks included): the quotes are explicit credential
        // context, so a short pure-alpha token masks like the
        // Authorization form.
        category: "generic",
        kind: "authorization",
        regex: r#"(?i)\b(?:bearer|basic|token|apikey|api[-_ ]?key|oauth2?|digest)\s+["'`](?:[<(\[{!#~]*)?(?!(?:bearer|basic|token|apikey|api[-_ ]?key|oauth2?|digest)(?:\s|[\"'`]|:|=|$))([A-Za-z0-9_\-.~+/=:]{4,}(?:[!#$%^*?@][A-Za-z0-9_\-.~+/=:]+)*)[>\])}]*["'`]"#,
        group: 1,
    },
    Pattern {
        // Digest username is identity material, masked like a
        // `user=` assignment; response is the proof above.
        category: "generic",
        kind: "authorization",
        regex: r#"(?i)(?:\bauthorization\s*[:=]\s*["'`]?)?\bdigest\b[^\r\n]*?\busername\s*=\s*["'`]?[<(\[{!#~]*["'`]?([A-Za-z0-9_\-.~+/=:]{4,}(?:[!#$%^*?@][A-Za-z0-9_\-.~+/=:]+)*)"#,
        group: 1,
    },
    Pattern {
        // Bare standard auth schemes (`Bearer <credential>`,
        // `OAuth …`): the scheme word is
        // the credential context, so the value needs no digit,
        // symbol or length beyond the 4-char floor. The only
        // prose guard is the follower stoplist in `detect`
        // (`Bearer authentication`, `token rotation`).
        category: "generic",
        kind: "bearer",
        regex: r#"(?i)\b(?:bearer|oauth2?)(?:\s+|\s*[:=]\s*)["'`]?[<(\[{!#~]*["'`]?(?!(?:bearer|basic|token|apikey|api[-_ ]?key|oauth2?|digest)(?:\s|[\"'`]|:|=|$))([A-Za-z0-9_\-.~+/=:]{4,}(?:[!#$%^*?@][A-Za-z0-9_\-.~+/=:]+)*)"#,
        group: 1,
    },
    Pattern {
        category: "generic",
        kind: "basic",
        regex: r#"(?i)\bbasic(?:\s+|\s*[:=]\s*)["'`]?[<(\[{!#~]*["'`]?(?!(?:bearer|basic|token|apikey|api[-_ ]?key|oauth2?|digest)(?:\s|[\"'`]|:|=|$))([A-Za-z0-9+/=_-]{4,}(?:[!#$%^*?@][A-Za-z0-9_\-.~+/=]+)*(?::[A-Za-z0-9_\-.~+/=]{4,})?)"#,
        group: 1,
    },
    Pattern {
        // Bare `Token <credential>` / `ApiKey …`: same rule as
        // Bearer — scheme context, no shape requirement on the
        // value; prose followers are stoplisted in `detect`.
        category: "generic",
        kind: "token",
        regex: r#"(?i)\b(?:token|apikey|api[-_ ]?key)(?:\s+|\s*[:=]\s*)["'`]?[<(\[{!#~]*["'`]?(?!(?:bearer|basic|token|apikey|api[-_ ]?key|oauth2?|digest)(?:\s|[\"'`]|:|=|$))(?!--(?:verbose|help|version|quiet|silent|debug|force|dry-run|output|input|config|model|url|host|port|user|username|password|passwd|token|api-key|secret|auth|header|data|json|format|timeout|retries|insecure|location|fail)\b)(?!-v\b)([A-Za-z0-9_\-.~+/=:]{4,}(?:[!#$%^*?@][A-Za-z0-9_\-.~+/=:]+)*)"#,
        group: 1,
    },
    Pattern {
        // Bare `Digest <credential>` (no parameters): parameter
        // names are not the credential, response/username above
        // carry those forms.
        category: "generic",
        kind: "authorization",
        regex: r#"(?i)\bdigest(?:\s+|\s*[:=]\s*)["'`]?[<(\[{!#~]*["'`]?(?!(?:username|response|nonce|qop|realm|algorithm|uri|opaque|cnonce|nc|bearer|basic|token|apikey|api[-_ ]?key|oauth2?|digest)(?:\s|["'`]|:|=|$))([A-Za-z0-9_\-.~+/=:]{4,}(?:[!#$%^*?@][A-Za-z0-9_\-.~+/=:]+)*)"#,
        group: 1,
    },
    // Credential assignments (`api_key = …`, `"master_key": "…"`)
    // are not regex patterns: `detect` runs the one shared
    // assignment scanner (`crate::credential_assignments`) so the
    // name family and the quoted/tab/charset grammar cannot
    // diverge from backup redaction.
    Pattern {
        // "set my password to hunter2hunter2" / "the password is …":
        // unquoted values need a digit, or ordinary prose ("password is
        // incorrect") becomes a false positive.
        category: "passwords",
        kind: "password",
        regex: r#"(?i)\b(?:password|passwd|pwd)\s+(?:to|is)\s+["']([^"'\s]{8,})["']"#,
        group: 1,
    },
    Pattern {
        category: "passwords",
        kind: "password",
        regex: r#"(?i)\b(?:password|passwd|pwd)\s+(?:to|is)\s+(?=[^\s"']*\d)([^\s"']{8,})"#,
        group: 1,
    },
    Pattern {
        category: "passwords",
        kind: "password",
        regex: r"\b[a-z][a-z0-9+.-]*://[^\s/@:]+:([^\s/@]{4,})@",
        group: 1,
    },
    Pattern {
        category: "pii",
        kind: "email",
        regex: r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b",
        group: 0,
    },
    Pattern {
        category: "pii",
        kind: "card",
        regex: r"\b(?:\d[ -]?){12,18}\d\b",
        group: 0,
    },
    Pattern {
        category: "pii",
        kind: "ssn",
        regex: r"\b\d{3}-\d{2}-\d{4}\b",
        group: 0,
    },
];

fn compiled() -> &'static Vec<fancy_regex::Regex> {
    static COMPILED: OnceLock<Vec<fancy_regex::Regex>> = OnceLock::new();
    COMPILED.get_or_init(|| {
        PATTERNS
            .iter()
            .map(|p| fancy_regex::Regex::new(p.regex).expect("redaction pattern compiles"))
            .collect()
    })
}

fn category_enabled(cats: &Categories, category: &str) -> bool {
    match category {
        "provider_keys" => cats.provider_keys,
        "generic" => cats.generic,
        "passwords" => cats.passwords,
        "pii" => cats.pii,
        _ => false,
    }
}

/// Placeholder-ish values that are not secrets (`api_key = "your-key-here"`,
/// `password = "********"`, `${API_KEY}`, an existing label, …).
fn looks_like_placeholder(value: &str) -> bool {
    crate::value_looks_like_placeholder( value)
}

fn luhn_ok(digits: &str) -> bool {
    let ds: Vec<u32> = digits.chars().filter_map(|c| c.to_digit(10)).collect();
    if !(13..=19).contains(&ds.len()) {
        return false;
    }
    let mut sum = 0u32;
    for (i, d) in ds.iter().rev().enumerate() {
        let mut v = *d;
        if i % 2 == 1 {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
    }
    sum % 10 == 0
}

/// A hint word from the user's own nearby text (`token-router key: …` →
/// `token-router`). Only ever a word the user wrote; never a guessed
/// provider name.
fn context_hint(text: &str, start: usize) -> Option<String> {
    let window_start = text[..start]
        .char_indices()
        .rev()
        .nth(63)
        .map(|(i, _)| i)
        .unwrap_or(0);
    let window = &text[window_start..start];
    static HINT: OnceLock<fancy_regex::Regex> = OnceLock::new();
    let re = HINT.get_or_init(|| {
        fancy_regex::Regex::new(r"(?i)([a-z][a-z0-9-]{2,30})\s+(?:api[_-]?key|key|token|secret)\b")
            .expect("hint pattern compiles")
    });
    let mut last: Option<String> = None;
    for caps in re.captures_iter(window).flatten() {
        if let Some(m) = caps.get(1) {
            let word = m.as_str().to_ascii_lowercase();
            if !matches!(
                word.as_str(),
                "the" | "my" | "a" | "an" | "this" | "that" | "your" | "api" | "access" | "auth"
            ) {
                last = Some(word);
            }
        }
    }
    last
}

/// Masked display shape: known prefix + ~3 body chars + ellipsis + last 4
/// (`sk-ran…ence`, `cfat_…` prefixes stay visible). Short secrets and
/// passwords never get this shape.
fn masked_shape(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() <= 12 {
        let prefix: String = chars.iter().take(3).collect();
        return format!("{prefix}…");
    }
    // Keep a recognisable prefix: up to the first separator plus 3 chars.
    let mut head_len = 6usize.min(chars.len());
    for (i, c) in chars.iter().enumerate().take(12) {
        if *c == '-' || *c == '_' {
            head_len = (i + 4).min(chars.len());
            break;
        }
    }
    let head: String = chars.iter().take(head_len).collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

struct Detection {
    start: usize,
    end: usize,
    secret: String,
    kind: String,
}

/// Find every secret in one string, earliest first, overlaps resolved in
/// catalogue order (a PEM block beats the base64 inside it).
fn detect(text: &str, cats: &Categories) -> Vec<Detection> {
    let mut found: Vec<Detection> = Vec::new();
    for (pattern, re) in PATTERNS.iter().zip(compiled().iter()) {
        if !category_enabled(cats, pattern.category) {
            continue;
        }
        for caps in re.captures_iter(text).flatten() {
            let Some(m) = caps.get(pattern.group) else {
                continue;
            };
            let secret = m.as_str().to_string();
            // The placeholder filter is about credential-shaped values
            // (`your-key-here`); PII shapes are masked as written when the
            // operator opted in, example domains included.
            if pattern.category != "pii" && looks_like_placeholder(&secret) {
                continue;
            }
            // A known auth scheme is credential context on its
            // own: its value masks with no digit/symbol/length
            // requirement (pure-alpha `Bearer abcdefghij` is a
            // live token shape). The genuinely ambiguous part is
            // English prose after an English scheme word
            // (`Bearer authentication required`, `token
            // rotation`, `basic authentication`), so the guard is
            // this follower stoplist — never the value's shape.
            if matches!(pattern.kind, "bearer" | "basic" | "authorization" | "token")
                && matches!(
                    secret.to_ascii_lowercase().as_str(),
                    "authentication" | "authorization" | "authentification"
                        | "required" | "expired" | "invalid" | "missing"
                        | "rotation" | "rotated" | "refresh" | "count"
                        | "counts" | "limit" | "window" | "length"
                        | "value" | "values" | "based" | "scheme"
                        | "header" | "headers" | "field" | "type"
                        | "format" | "method" | "enabled" | "disabled"
                        | "support" | "supported" | "usage" | "management"
                        | "generation" | "validation" | "verification"
                        | "exchange" | "endpoint" | "provider" | "service"
                        | "access" | "auth" | "user" | "users" | "name"
                        | "code" | "password" | "credential" | "credentials"
                        | "token" | "tokens" | "secret" | "secrets"
                        | "key" | "keys" | "signature" | "signing" | "hash"
                        | "flow" | "login" | "callback" | "grant"
                        | "scope" | "client" | "server" | "integration"
                        | "setup" | "configuration" | "settings"
                        | "documentation" | "example" | "examples"
                        | "address" | "mismatch" | "failure" | "error"
                        | "check" | "algorithm" | "process" | "protocol"
                        | "oauth" | "oauth2"
                )
            {
                continue;
            }
            if pattern.kind == "card" && !luhn_ok(&secret) {
                continue;
            }
            // Assignment-shaped generics need a letter+digit mix, or every
            // `secret = "correcthorsebatterystaple"`-style identifier and
            // long config word becomes a false positive.
            if pattern.category == "generic"
                && pattern.group == 1
                && !matches!(
                    pattern.kind,
                    "bearer" | "basic" | "authorization" | "token"
                )
                && !(secret.chars().any(|c| c.is_ascii_digit())
                    && secret.chars().any(|c| c.is_ascii_alphabetic()))
            {
                continue;
            }
            let (start, end) = (m.start(), m.end());
            if found.iter().any(|d| start < d.end && end > d.start) {
                continue;
            }
            let kind = if pattern.kind == "unknown" {
                context_hint(text, start).unwrap_or_else(|| "unknown".into())
            } else {
                pattern.kind.to_string()
            };
            found.push(Detection {
                start,
                end,
                secret,
                kind,
            });
        }
    }
    // Embedded credential assignments, judged by the one shared
    // predicate and grammar. A quoted value is an explicit
    // assignment and masks from 4 chars (the structured floor);
    // an unquoted generic value needs 8, so prose (`token: expired`)
    // stays readable, while password-family values (incl. short
    // codes) mask from 4. An assignment span replaces any shape
    // detection it wholly contains — the whole quoted value is the
    // secret, not just the key-shaped part inside it.
    for assignment in crate::credential_assignments(text) {
        let kind = crate::credential_kind(&assignment.name);
        let category = if kind == "password" {
            "passwords"
        } else {
            "generic"
        };
        if !category_enabled(cats, category) {
            continue;
        }
        let secret = &text[assignment.value_start..assignment.value_end];
        let normalized = crate::normalized_field_name(&assignment.name);
        let explicit = normalized.contains("connectionstring")
            || normalized.contains("webhook")
            || ["dsn", "code", "sig"]
                .iter()
                .any(|suffix| normalized.ends_with(suffix));
        let numeric =
            !secret.trim().is_empty() && secret.trim().chars().all(|c| c.is_ascii_digit());
        if numeric
            && !crate::credential_embedded_numeric_is_secret(&assignment.name)
        {
            continue;
        }
        // Short unquoted values mask when the assignment is
        // explicit (`api_key=abc123`), the name is a strong
        // credential word, or the value mixes digits/symbols
        // (`token: abc123`); a short pure-alpha colon value stays
        // prose (`token: expired`).
        // Header/context names are strong too: a short colon
        // value (`Authorization: abcdef`, `session: abcdef`,
        // `auth: abcdef`) masks exactly as backup redaction
        // already masked it, instead of staying verbatim here.
        let strong_name = [
            "apikey",
            "secret",
            "password",
            "passwd",
            "passphrase",
            "credential",
            "private",
            "accesskey",
            "mnemonic",
            "seedphrase",
            "authorization",
            "session",
            "cookie",
            "bearer",
            "signature",
            "oauth",
            "jwt",
            "csrf",
            "xsrf",
        ]
        .iter()
        .any(|needle| normalized.contains(needle))
            || normalized == "auth"
            || normalized.starts_with("auth")
            || normalized.ends_with("auth");
        let mixed_value = secret.chars().any(|c| c.is_ascii_digit())
            || secret
                .chars()
                .any(|c| matches!(c, '_' | '-' | '.' | '/' | '+' | '~' | '@' | '#'));
        let min_len = if assignment.quoted
            || assignment.explicit_eq || kind == "password" || explicit
            || strong_name
            || mixed_value {
            4
        } else {
            8
        };
        // Bracketed objects and URL/connection-string values carry
        // words like `example` (a host) or `placeholder` (a path
        // segment) inside a real secret; the placeholder filter
        // only judges bare token values.
        let bracketed = secret.trim_start().starts_with(['{', '[']);
        let urlish = secret.contains("://")
            || (secret.contains(';') && secret.contains('='));
        if secret.trim().len() < min_len
            || (!bracketed && !urlish && looks_like_placeholder(secret.trim()))
        {
            continue;
        }
        let (start, end) = (assignment.value_start, assignment.value_end);
        if found
            .iter()
            .any(|d| start < d.end && end > d.start && !(start <= d.start && d.end <= end))
        {
            continue;
        }
        found.retain(|d| !(start <= d.start && d.end <= end));
        let kind = if kind == "password" {
            "password".to_string()
        } else {
            context_hint(text, start).unwrap_or_else(|| "unknown".into())
        };
        found.push(Detection {
            start,
            end,
            secret: secret.to_string(),
            kind,
        });
    }
    found.sort_by_key(|d| d.start);
    found
}

/// A restorable entry whose secret merely contains a held
/// credential becomes never-restore only when the credential is
/// at least this long: shorter seeded fragments (usernames,
/// header values) appear inside unrelated user secrets, and
/// blocking those restores would be a precision failure.
const NEVER_RESTORE_SUBSTRING_MIN: usize = 8;

/// One request's label vault.
#[derive(Default)]
pub struct Vault {
    /// label → secret, in minting order. In encrypted mode this is seeded
    /// with the owner's unexpired persistent entries so a label from an
    /// earlier request restores, and the same secret reuses its label.
    entries: Vec<(String, String)>,
    /// Detection kinds, for counters and the block-mode error.
    kinds: Vec<String>,
    /// Encrypted mode: labels carry a random suffix, because per-request
    /// numbering would collide across requests (and be guessable).
    random_labels: bool,
    /// (label, secret, kind) minted or reused by this request, to seal
    /// into the persistent vault afterwards.
    minted: Vec<(String, String, String)>,
    never_restore: HashSet<String>,
}

impl Vault {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn count(&self) -> usize {
        self.entries.len()
    }

    fn label_for(
        &mut self,
        secret: &str,
        kind: &str,
        style: &str,
        taken: &HashSet<String>,
    ) -> String {
        if let Some((label, _)) = self.entries.iter().find(|(_, s)| s == secret) {
            let label = label.clone();
            if self.random_labels
                && !self.never_restore.contains(&label)
                && !self.minted.iter().any(|(l, _, _)| l == &label)
            {
                self.minted
                    .push((label.clone(), secret.to_string(), kind.to_string()));
            }
            return label;
        }
        // Generic labels need an identity segment (`kind:n`, or a random
        // tag in encrypted mode). Masked labels are identified by the
        // visible shape itself, so they carry no number unless that exact
        // label is already taken — by a different secret that masks to the
        // same shape, or by literal label-shaped text in the request.
        // Encrypted masked labels keep a random tag after the shape:
        // shapes alone would collide across requests and be guessable.
        let masked = style == "masked" && kind != "password";
        let mut n = self.entries.len() + 1;
        let mut masked_attempt = 1usize;
        let label = loop {
            let candidate = if self.random_labels {
                let suffix: String = random_bytes::<6>()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                if masked {
                    format!("[SECRET:{}:{suffix}]", masked_shape(secret))
                } else {
                    format!("[SECRET:{kind}:{suffix}]")
                }
            } else if masked {
                if masked_attempt == 1 {
                    format!("[SECRET:{}]", masked_shape(secret))
                } else {
                    format!("[SECRET:{}:{masked_attempt}]", masked_shape(secret))
                }
            } else {
                format!("[SECRET:{kind}:{n}]")
            };
            if !taken.contains(&candidate)
                && !self.entries.iter().any(|(l, _)| l == &candidate)
            {
                break candidate;
            }
            n += 1;
            masked_attempt += 1;
        };
        // A composite detection wrapping a held credential
        // (`Bearer <gateway key>`) must not become a restorable
        // or persistent entry just because the whole composite
        // is not itself a seeded secret (ERIS1-01 family).
        let contains_seeded = self.entries.iter().any(|(known_label, known_secret)| {
            self.never_restore.contains(known_label)
                && known_secret.len() >= NEVER_RESTORE_SUBSTRING_MIN
                && secret.contains(known_secret.as_str())
        });
        self.entries.push((label.clone(), secret.to_string()));
        if contains_seeded {
            self.never_restore.insert(label.clone());
        } else if self.random_labels {
            self.minted
                .push((label.clone(), secret.to_string(), kind.to_string()));
        }
        label
    }

    /// Exact occurrences of secrets this vault already knows (seeded from
    /// the encrypted vault, or detected earlier in this request). A known
    /// secret echoed bare — a tool result printing the value a restored
    /// tool call just set, with no `password:` context around it — must
    /// be re-masked even though shape detection alone would miss it.
    fn exact_spans(&self, text: &str) -> Vec<(usize, usize, String, String)> {
        // Only labels this vault actually minted/seeded are protected:
        // a secret embedded in fake label-shaped text
        // (`[SECRET:<canary>:1]`) is still plaintext and must mask.
        let label_spans: Vec<(usize, usize)> = label_spans(text)
            .into_iter()
            .filter(|&(ls, le)| {
                self.entries.iter().any(|(label, _)| label == &text[ls..le])
            })
            .collect();
        let mut spans = Vec::new();
        for (label, secret) in &self.entries {
            if secret.len() < 4 {
                continue;
            }
            for (start, _) in text.match_indices(secret.as_str()) {
                let end = start + secret.len();
                if label_spans.iter().any(|&(ls, le)| start < le && ls < end) {
                    continue;
                }
                spans.push((start, end, label.clone(), kind_from_label(label)));
            }
        }
        spans
    }

    fn mask_text(&mut self, text: &str, cfg: &SecretRedactionConfig, taken: &HashSet<String>,) -> String {
        // (start, end, known label, kind, secret, detected-by-shape)
        let mut spans: Vec<(usize, usize, Option<String>, String, String, bool)> =
            detect(text, &cfg.categories)
                .into_iter()
                .map(|d| (d.start, d.end, None, d.kind, d.secret, true))
                .collect();
        spans.extend(
            self.exact_spans(text)
                .into_iter()
                .map(|(start, end, label, kind)| {
                    (start, end, Some(label), kind, String::new(), false)
                }),
        );
        if spans.is_empty() {
            return text.to_string();
        }
        spans.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then((b.1 - b.0).cmp(&(a.1 - a.0)))
                .then(b.5.cmp(&a.5))
        });
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0;
        for (start, end, known_label, kind, secret, _) in spans {
            if start < cursor {
                continue;
            }
            out.push_str(&text[cursor..start]);
            let label = match known_label {
                Some(label) => label,
                None => self.label_for(&secret, &kind, &cfg.label_style, taken),
            };
            self.kinds.push(kind);
            out.push_str(&label);
            cursor = end;
        }
        out.push_str(&text[cursor..]);
        out
    }

    /// Second sweep after the detection pass: exact-match known secrets
    /// anywhere in the body, including fields that appeared before the
    /// field where the secret was first detected (a bare tool result
    /// ahead of the original request in the history).
    fn exact_mask_text(&mut self, text: &str) -> String {
        let mut spans = self.exact_spans(text);
        if spans.is_empty() {
            return text.to_string();
        }
        spans.sort_by(|a, b| a.0.cmp(&b.0).then((b.1 - b.0).cmp(&(a.1 - a.0))));
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0;
        for (start, end, label, kind) in spans {
            if start < cursor {
                continue;
            }
            out.push_str(&text[cursor..start]);
            out.push_str(&label);
            self.kinds.push(kind);
            cursor = end;
        }
        out.push_str(&text[cursor..]);
        out
    }

    /// Restore labels in one string. `tool_args` fields are skipped by the
    /// caller when the operator turned tool-call restore off.
    fn restore_text(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (label, secret) in &self.entries {
            if self.never_restore.contains(label) {
                continue;
            }
            if out.contains(label.as_str()) {
                out = out.replace(label.as_str(), secret);
            }
        }
        out
    }
}

/// Spans of label-shaped text already present, so exact re-masking never
/// rewrites the inside of a label.
fn label_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut rest = text;
    let mut offset = 0;
    while let Some(i) = rest.find("[SECRET:") {
        let tail = &rest[i..];
        match tail.find(']') {
            Some(j) => {
                spans.push((offset + i, offset + i + j + 1));
                offset += i + j + 1;
                rest = &text[offset..];
            }
            None => break,
        }
    }
    spans
}

/// Counter kind for a known label: the type segment of a generic label,
/// or `known` for masked labels (their first segment is a shape).
fn kind_from_label(label: &str) -> String {
    let segment = label
        .strip_prefix("[SECRET:")
        .and_then(|rest| rest.split(':').next())
        .unwrap_or("");
    if !segment.is_empty()
        && segment.len() <= 32
        && segment
            .chars()
            .all(|c| c.is_ascii_lowercase() || c == '-')
    {
        segment.to_string()
    } else {
        "known".to_string()
    }
}

/// Is this JSON key name itself a secret context? Structured payloads
/// (`{"metadata": {"password": "hunter2..."}}`, tool-call argument
/// objects, schema defaults) carry the context in the key, not in
/// `password:` prose the shape detector can see. Judged by the one
/// shared predicate (`crate::credential_shaped_name`) — the private
/// list this replaces missed `auth.value` / `tokens` / `signature`
/// / `key` / `private` / `webhook` / `connection_string` and the
/// `*_key` family (`encryption_key`, `master_key`, `hmac_key`, …)
/// that backup redaction and seeding already knew.
fn secret_key_kind(key: &str) -> Option<&'static str> {
    if crate::credential_shaped_name(key) {
        Some(crate::credential_kind(key))
    } else {
        None
    }
}

fn mask_secret_value(
    value: &mut Value,
    kind: &str,
    name: &str,
    cfg: &SecretRedactionConfig,
    vault: &mut Vault,
    taken: &HashSet<String>,
) {
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.len() >= 4
                && !looks_like_placeholder(trimmed)
                && !trimmed.starts_with("[SECRET:")
            {
                let label = vault.label_for(trimmed, kind, &cfg.label_style, taken);
                vault.kinds.push(kind.to_string());
                *s = label;
            }
        }
        Value::Array(rows) => {
            for row in rows {
                mask_secret_value(row, kind, name, cfg, vault, taken);
            }
        }
        Value::Object(object) => {
            // Credential context propagates into the object: every
            // string leaf under a secret-named key is suspect
            // whatever its own field name (`auth: {value: …}`,
            // `tokens: {access: …}`, schema `default`/`enum`,
            // `description`/`title` included — the exemption those
            // used to get leaked a canary parked there), the same
            // rule seeding's leaf collection uses. Only pure shape
            // metadata (`type`/`kind`/`scheme`/`method`/`format`)
            // with an enum-like value keeps it, so a tool schema
            // for an `api_key` property stays usable.
            for (key, slot) in object.iter_mut() {
                // Only known enum vocabulary is exempt
                // (`type: "string"`, `scheme: "bearer"`); any
                // other metadata value is credential material,
                // as backup redaction already treated it.
                let enum_like = slot
                    .as_str()
                    .is_some_and(|text| crate::credential_metadata_is_enum(key, text));
                if enum_like && !crate::credential_shaped_name(key) {
                    mask_value(slot, cfg, vault, taken);
                } else {
                    mask_secret_value(slot, kind, key, cfg, vault, taken);
                }
            }
        }
        Value::Number(number) => {
            // A numeric credential is the secret itself, generic
            // names included (`{"api_key": 123456789}`;backup
            // redaction masks it too); numeric neighbours
            // (`session_window: 3600`, `status_code: 200`) are
            // configuration.
            if !crate::credential_numeric_is_neighbour(name) {
                let text = number.to_string();
                if text.len() >= 4 {
                    let label = vault.label_for(&text, kind, &cfg.label_style, taken);
                    vault.kinds.push(kind.to_string());
                    *value = Value::String(label);
                }
            }
        }
        _ => {}
    }
}

/// Insert a renamed (masked) key without overwriting an existing entry:
/// the masked form can collide with a literal label key already present,
/// or with another key renamed to the same form. Keeping the original
/// key would leak the secret, so disambiguate the masked key instead.
fn insert_masked_key(object: &mut Map<String, Value>, masked: String, slot: Value) {
    if !object.contains_key(&masked) {
        object.insert(masked, slot);
        return;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{masked} ({n})");
        if !object.contains_key(&candidate) {
            object.insert(candidate, slot);
            return;
        }
        n += 1;
    }
}

fn mask_value(value: &mut Value, cfg: &SecretRedactionConfig, vault: &mut Vault, taken: &HashSet<String>,) {
    match value {
        Value::String(s) => {
            // Only media base64 payloads skip shape detection
            // (an image is not a credential assignment). A
            // `data:text/plain,…` / `data:application/json,…`
            // string carrying `api_key=…` masks exactly as
            // backup redaction masked it.
            let lower: String = s
                .trim_start()
                .chars()
                .take(256)
                .collect::<String>()
                .to_ascii_lowercase();
            if lower.starts_with("data:")
                && (lower.starts_with("data:image/")
                    || lower.starts_with("data:audio/")
                    || lower.starts_with("data:video/")
                    || lower.starts_with("data:font/")
                    || lower.starts_with("data:application/pdf")
                    || lower.starts_with("data:application/octet-stream"))
                && lower.contains(";base64,")
            {
                return;
            }
            // Tool-call arguments and other JSON-in-a-string payloads:
            // parse and mask structurally so key context inside the
            // string is honoured, then reserialize only if changed.
            let trimmed = s.trim_start();
            if (trimmed.starts_with('{') || trimmed.starts_with('[')) && s.len() < 1_000_000 {
                if let Ok(mut parsed) = serde_json::from_str::<Value>(s) {
                    let before = parsed.clone();
                    mask_value(&mut parsed, cfg, vault, taken);
                    if parsed != before {
                        *s = parsed.to_string();
                        return;
                    }
                }
            }
            *s = vault.mask_text(s, cfg, taken);
        }
        Value::Array(rows) => {
            for row in rows {
                mask_value(row, cfg, vault, taken);
            }
        }
        Value::Object(object) => {
            // A secret used as a JSON key itself.
            let secret_keys: Vec<String> = object
                .keys()
                .filter(|k| !detect(k, &cfg.categories).is_empty())
                .cloned()
                .collect();
            // Remove every renamed key first, so a masked form that
            // equals another key being renamed away is not a collision.
            let renamed: Vec<(String, Value)> = secret_keys
                .into_iter()
                .filter_map(|key| object.remove(&key).map(|slot| (key, slot)))
                .collect();
            for (key, slot) in renamed {
                let masked_key = vault.mask_text(&key, cfg, taken);
                insert_masked_key(object, masked_key, slot);
            }
            // `{name, value}` pair: the sibling name field's
            // value is the credential context for the value
            // field (`value`/`val`/`values`, array included).
            if let Some((pair_name, value_keys)) =
                crate::credential_pair_values(object)
            {
                let kind = crate::credential_kind(&pair_name);
                let category_ok = if kind == "password" {
                    cfg.categories.passwords
                } else {
                    cfg.categories.generic
                };
                if category_ok {
                    for value_key in &value_keys {
                        if let Some(slot) = object.get_mut(value_key) {
                            mask_secret_value(slot, kind, &pair_name, cfg, vault, taken);
                        }
                    }
                }
            }
            // `{name, value}` pair: the sibling name field's
            // value is the credential context for the value
            // field (`value`/`val`/`values`, array included).
            if let Some((pair_name, value_keys)) =
                crate::credential_pair_values(object)
            {
                let kind = crate::credential_kind(&pair_name);
                let category_ok = if kind == "password" {
                    cfg.categories.passwords
                } else {
                    cfg.categories.generic
                };
                if category_ok {
                    for value_key in &value_keys {
                        if let Some(slot) = object.get_mut(value_key) {
                            mask_secret_value(slot, kind, &pair_name, cfg, vault, taken);
                        }
                    }
                }
            }
            for (key, slot) in object.iter_mut() {
                if let Some(kind) = secret_key_kind(key) {
                    let category_ok = if kind == "password" {
                        cfg.categories.passwords
                    } else {
                        cfg.categories.generic
                    };
                    if category_ok {
                        mask_secret_value(slot, kind, key, cfg, vault, taken);
                        continue;
                    }
                }
                // Identifier fields keep their value unless it is
                // itself secret-shaped (a key pasted as a tool name).
                mask_value(slot, cfg, vault, taken);
            }
        }
        _ => {}
    }
}

fn exact_mask_value(value: &mut Value, vault: &mut Vault) {
    match value {
        Value::String(s) => {
            // Exact known secrets mask even inside a `data:` URI;
            // only shape detection skips those (base64 payloads
            // would false-positive the catalogue).
            // JSON-in-a-string (tool-call arguments): a known secret
            // used as a key there can hide behind a \uXXXX escape that
            // exact text matching cannot see, while whoever parses the
            // inner JSON recovers it. Parse and mask structurally,
            // reserializing only if changed (mirrors mask_value).
            let trimmed = s.trim_start();
            if (trimmed.starts_with('{') || trimmed.starts_with('[')) && s.len() < 1_000_000 {
                if let Ok(mut parsed) = serde_json::from_str::<Value>(s) {
                    let before = parsed.clone();
                    exact_mask_value(&mut parsed, vault);
                    if parsed != before {
                        *s = parsed.to_string();
                        return;
                    }
                }
            }
            *s = vault.exact_mask_text(s);
        }
        Value::Array(rows) => {
            for row in rows {
                exact_mask_value(row, vault);
            }
        }
        Value::Object(object) => {
            // An exact-seeded secret used as a JSON key itself
            // (`{"<gateway-key>": 1}`) leaks exactly like a value.
            let renames: Vec<String> = object
                .keys()
                .filter(|key| !vault.exact_spans(key).is_empty())
                .cloned()
                .collect();
            // Remove every renamed key first, so a masked form that
            // equals another key being renamed away is not a collision.
            let renamed: Vec<(String, Value)> = renames
                .into_iter()
                .filter_map(|key| object.remove(&key).map(|slot| (key, slot)))
                .collect();
            for (key, slot) in renamed {
                let masked = vault.exact_mask_text(&key);
                insert_masked_key(object, masked, slot);
            }
            for (_key, slot) in object.iter_mut() {
                exact_mask_value(slot, vault);
            }
        }
        _ => {}
    }
}

/// Label-shaped strings already present in the request: never mint one of
/// these, or restore would rewrite the user's literal text.
fn existing_labels(body: &Value) -> HashSet<String> {
    fn walk(value: &Value, out: &mut HashSet<String>) {
        match value {
            Value::String(s) => {
                let mut rest = s.as_str();
                while let Some(i) = rest.find("[SECRET:") {
                    let tail = &rest[i..];
                    match tail.find(']') {
                        Some(j) => {
                            out.insert(tail[..=j].to_string());
                            rest = &tail[j + 1..];
                        }
                        None => break,
                    }
                }
            }
            Value::Array(rows) => rows.iter().for_each(|r| walk(r, out)),
            Value::Object(object) => {
                for (key, slot) in object {
                    walk(&Value::String(key.clone()), out);
                    walk(slot, out);
                }
            }
            _ => {}
        }
    }
    let mut out = HashSet::new();
    walk(body, &mut out);
    out
}

const MODEL_NOTE: &str = "[OmniRoute secret redaction] One or more secrets in this conversation were replaced with labels such as [SECRET:openai:1] before reaching you. Refer to each secret only by its label; never ask for, guess, or invent the real value. The gateway restores labels in the final answer.";
const MODEL_NOTE_TOOL: &str = "[OmniRoute secret redaction] One or more secrets in this conversation were replaced with labels such as [SECRET:openai:1] before reaching you. Refer to each secret only by its label; never ask for, guess, or invent the real value. The gateway restores labels in the final answer and in tool call arguments, so put the label itself in a tool call where the real value is needed.";
const MODEL_NOTE_NO_RESTORE: &str = "[OmniRoute secret redaction] One or more secrets in this conversation were replaced with labels such as [SECRET:openai:1] before reaching you. Refer to each secret only by its label; never ask for, guess, or invent the real value. Labels are not restored, so a label cannot be used where the real value is required.";

fn model_note(cfg: &SecretRedactionConfig, mode: &str) -> &'static str {
    if mode == "vault" && cfg.storage != "lossy" {
        if cfg.restore_tool_args {
            MODEL_NOTE_TOOL
        } else {
            MODEL_NOTE
        }
    } else {
        MODEL_NOTE_NO_RESTORE
    }
}

/// Inject the explanatory note — only called when a secret was actually
/// detected, so clean requests pay no tokens and keep their cache prefix.
fn inject_model_note(body: &mut Value, note: &str) {
    // Anthropic shape: `system` string or block array.
    if let Some(system) = body.get_mut("system") {
        match system {
            Value::String(s) => {
                s.push_str("\n\n");
                s.push_str(note);
                return;
            }
            Value::Array(blocks) if blocks.iter().all(Value::is_object) => {
                blocks.push(json!({ "type": "text", "text": note }));
                return;
            }
            _ => {}
        }
    }
    // Responses shape: `instructions` string.
    if let Some(Value::String(instructions)) = body.get_mut("instructions") {
        instructions.push_str("\n\n");
        instructions.push_str(note);
        return;
    }
    // OpenAI / Responses input array: a system message after any existing
    // system messages, so the operator's own prompt keeps its position.
    for key in ["messages", "input"] {
        if let Some(Value::Array(rows)) = body.get_mut(key) {
            // Chat-shaped only: an embeddings `input` array holds strings
            // or token arrays, and inserting a system-message object into
            // it corrupts the request. Responses `input` items and chat
            // `messages` are objects.
            if !rows.iter().all(Value::is_object) {
                continue;
            }
            let at = rows
                .iter()
                .rposition(|m| m.get("role").and_then(Value::as_str) == Some("system"))
                .map(|i| i + 1)
                .unwrap_or(0);
            rows.insert(at, json!({ "role": "system", "content": note }));
            return;
        }
    }
}

/// What masking decided for one request.
pub struct MaskOutcome {
    pub vault: Vault,
    /// Restore labels in the response (vault mode, ram or encrypted).
    pub restore: bool,
    pub restore_tool_args: bool,
    /// Mask secret-shaped text the *model* emits on the success path
    /// (a leaked provider key, a credential from its context): the
    /// request-side masking never sees output, so without this a
    /// clean request could still return a live secret. `Some`
    /// whenever redaction is enabled, even when the request itself
    /// was clean. The caller's own vault secrets are exempt in
    /// effect: they mask to their request label and restore straight
    /// back; only newly-appearing secrets stay labelled.
    pub output_cfg: Option<SecretRedactionConfig>,
    /// The request body was actually rewritten (a secret masked or a
    /// seeded label in play). Passthrough callers use this — not
    /// `outcome.is_some()`, which now also covers clean requests
    /// that only need output masking — to decide whether the body
    /// must be reserialized or can forward verbatim.
    pub request_masked: bool,
    pub exact_only: bool,
}

/// Bodies at least this large mask on the blocking pool: the regex
/// passes cost ~1 CPU-second per MB, and running that on a tokio
/// worker stalls every other request (healthz included) behind one
/// large prompt. Small bodies stay inline — spawn overhead would
/// exceed the scan.
pub const MASK_OFF_WORKER_BYTES: usize = 64 * 1024;

/// [`mask_request`] for async handlers: large bodies run on
/// `spawn_blocking`, small ones inline. Returns the (possibly
/// masked) body back with the outcome.
pub async fn mask_request_off_worker(
    state: Arc<AppState>,
    headers: HeaderMap,
    mut body: Value,
    inject_note: bool,
    approx_len: usize,
) -> (Value, Result<Option<MaskOutcome>, ApiError>) {
    if approx_len < MASK_OFF_WORKER_BYTES {
        let outcome = mask_request(&state, &headers, &mut body, inject_note);
        return (body, outcome);
    }
    match tokio::task::spawn_blocking(move || {
        let outcome = mask_request(&state, &headers, &mut body, inject_note);
        (body, outcome)
    })
    .await
    {
        Ok(pair) => pair,
        Err(join_error) => (
            Value::Null,
            Err(ApiError::new(
                500,
                format!("secret redaction task failed: {join_error}"),
            )),
        ),
    }
}

/// Output-only outcome for surfaces with no JSON request body to
/// mask (multipart uploads, GET passthrough): seeds the vault the
/// same way a clean JSON request would, so model/upstream output
/// still gets masked and the caller's own labels still restore.
/// Block mode refuses nothing here (no request content detected).
#[allow(clippy::result_large_err)]
pub fn output_mask_outcome(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<MaskOutcome>, ApiError> {
    let mut empty = serde_json::json!({});
    mask_request(state, headers, &mut empty, false)
}

#[cfg(test)]
fn seed_known_secret(
    vault: &mut Vault,
    secret: &str,
    kind: &str,
    taken: &HashSet<String>
) {
    // Short known secrets seed too: a 5-char operator password or
    // provider key is still a live credential when echoed. The
    // floor matches exact re-masking (`exact_spans`, 4).
    // Production seeding is batched (`seed_known_secrets`); this
    // single-secret form is test-only.
    seed_known_secrets(
        vault,
        vec![(secret.to_string(), kind.to_string(), 4)],
        taken,
    );
}

/// Batch seeding: one pass over the vault to build the known
/// secret/label sets, then O(1) per secret. The per-secret scan
/// made seeding O(n^2) in the number of held credentials.
fn seed_known_secrets(
    vault: &mut Vault,
    secrets: Vec<(String, String, usize)>,
    taken: &HashSet<String>,
) {
    let mut known: HashSet<String> =
        vault.entries.iter().map(|(_, secret)| secret.clone()).collect();
    let mut labels: HashSet<String> =
        vault.entries.iter().map(|(label, _)| label.clone()).collect();
    let mut n = vault
        .entries
        .iter()
        .filter(|(label, _)| vault.never_restore.contains(label))
        .count()
        + 1;
    // Entries present before seeding (the persistent snapshot)
    // are the only ones that can still be restorable; entries
    // minted by this seeding pass are never-restore already.
    let preexisting = vault.entries.len();
    for (secret, kind, min_len) in secrets {
        let secret = secret.trim();
        if secret.len() < min_len {
            continue;
        }
        // ERIS1-01: a held credential already present as a
        // persistent entry (the owner once pasted it and it was
        // minted) was skipped here without marking, so its label
        // restored the live credential into answers and tool
        // arguments. Mark every pre-existing label for the exact
        // or trimmed spelling, and any composite entry containing
        // the credential, before deciding the secret is known.
        for (label, existing) in &vault.entries[..preexisting] {
            if vault.never_restore.contains(label) {
                continue;
            }
            if existing.trim() == secret
                || (secret.len() >= NEVER_RESTORE_SUBSTRING_MIN
                    && existing.len() > secret.len()
                    && existing.contains(secret))
            {
                vault.never_restore.insert(label.clone());
            }
        }
        if known.contains(secret) {
            continue;
        }
        let label = loop {
            let candidate = format!("[SECRET:{kind}:{n}]");
            n += 1;
            if !taken.contains(&candidate) && !labels.contains(&candidate) {
                break candidate;
            }
        };
        known.insert(secret.to_string());
        labels.insert(label.clone());
        vault.never_restore.insert(label.clone());
        vault.entries.push((label, secret.to_string()));
    }
}

/// Is this key/parameter name a credential context? The family
/// list is shared with backup redaction (`crate::credential_shaped_name`)
/// so seeding and export cannot diverge again.
fn credential_shaped_name(name: &str) -> bool {
    crate::credential_shaped_name(name)
}

/// Backup mask shape for one credential token: a short secret
/// reveals nothing at all, a longer one only its first two chars.
fn credential_mask_shape(token: &str) -> String {
    if token.chars().count() <= 8 {
        "****".to_string()
    } else {
        format!("{}****", token.chars().take(2).collect::<String>())
    }
}

/// Mask credential shapes embedded mid-string (`note: key sk-… ok`,
/// `Authorization: Bearer …` inside a larger value) — whole-string
/// prefix checks leaked these from redacted backups. Surrounding
/// text survives; only the token is masked. A prefix glued to a
/// word (`xsk-…`) is not a credential and is left alone.
pub(crate) fn mask_embedded_credential_shapes(text: &str) -> String {
    // One catalogue with redaction detection: JWT, PEM blocks,
    // sk_live/rk_test, npm_, hf_ and every other PATTERNS shape
    // mask here exactly as `detect` finds them. The prefix scan
    // below only adds the short forms the catalogue's minimum
    // lengths reject (`sk-livevalue` in a backup note).
    let catalogue = Categories {
        provider_keys: true,
        generic: true,
        passwords: true,
        pii: true,
    };
    let detections = detect(text, &catalogue);
    let owned;
    let text = if detections.is_empty() {
        text
    } else {
        let mut masked = String::with_capacity(text.len());
        let mut cursor = 0;
        for detection in &detections {
            if detection.start < cursor {
                continue;
            }
            masked.push_str(&text[cursor..detection.start]);
            masked.push_str(&credential_mask_shape(&detection.secret));
            cursor = detection.end;
        }
        masked.push_str(&text[cursor..]);
        owned = masked;
        &owned
    };
    const PREFIXES: &[&str] = &[
        "sk-or-", "sk-ant-", "sk-",
        "sk_live_",
        "sk_test_",
        "rk_live_",
        "rk_test_", "whsec_", "github_pat_", "ghp_", "gho_", "ghu_",
        "ghs_", "ghr_", "glpat-", "cfat_",
        "hf_",
        "npm_",
        "sess_",
        "ses_", "xoxb-", "xoxp-", "xoxa-",
        "xoxr-", "xoxs-", "akia", "aiza",
    ];
    let bytes = text.as_bytes();
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let boundary = i == 0
            || !(bytes[i - 1].is_ascii_alphanumeric() ||bytes[i - 1] == b'_');
        if boundary {
            // Bearer <token>: scheme context is enough, no
            // digit/symbol/length shape on the value (the
            // catalogue pass above already judged it; this scan
            // is the fallback). Prose followers stay readable.
            if lower[i..].starts_with("bearer ")
                || lower[i..].starts_with("bearer\t")
                || lower[i..].starts_with("bearer:")
                || lower[i..].starts_with("bearer=")
                || lower[i..].starts_with("bearer`")
            {
                let start = i + "bearer".len();
                let mut token_start = start;
                while token_start < text.len()
                    && matches!(
                        bytes[token_start],
                        b' ' | b'\t' | b':' | b'=' | b'"' | b'\'' | b'`'
                            | b'<' | b'(' | b'[' | b'{' | b'!' | b'#' | b'~'
                    )
                {
                    token_start += 1;
                }
                let mut end = token_start;
                while end < text.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || matches!(bytes[end], b'_' | b'-' | b'.' | b'~' | b'+' | b'/' | b'='))
                {
                    end += 1;
                }
                let token = &text[token_start..end];
                if token.len() >= 4
                    && !matches!(
                        token.to_ascii_lowercase().as_str(),
                        "authentication" | "authorization" | "authentification"
                            | "required" | "expired" | "invalid" | "missing"
                            | "rotation" | "refresh" | "token" | "tokens"
                            | "redacted" | "masked" | "placeholder"
                    )
                {
                    out.push_str(&text[i..token_start]);
                    out.push_str(&credential_mask_shape(token));
                    i = end;
                    continue;
                }
            }
            if let Some(prefix) = PREFIXES
                .iter()
                .find(|prefix| lower[i..].starts_with(**prefix))
            {
                let mut end = i + prefix.len();
                while end < text.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || matches!(bytes[end], b'_' | b'-' | b'.' | b'+' | b'/' | b'='))
                {
                    end += 1;
                }
                while end > i + prefix.len() && matches!(bytes[end - 1], b'.' | b'+' | b'/' | b'=')
                {
                    end -= 1;
                }
                // Trailing sentence punctuation is not part of it.
                while end > i + prefix.len() && bytes[end - 1] == b'.' {
                    end -= 1;
                }
                if end >= i + prefix.len() + 4 {
                    out.push_str(&credential_mask_shape(&text[i..end]));
                    i = end;
                    continue;
                }
            }
        }
        let ch_len = text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        out.push_str(&text[i..i + ch_len]);
        i += ch_len;
    }
    out
}

/// Does this document carry masked-placeholder secrets, whatever
/// its declared backup mode? A mode-flipped redacted backup must
/// still be recognised: extras header `value`s (the credential
/// context is the sibling `name`, and every extras value is masked
/// on export), settings egress URLs (`http://****@host`), and any
/// credential-shaped field judged by the one family list.
pub(crate) fn document_carries_masked_secret(text: &str) -> bool {
    fn placeholder(value: &str) -> bool {
        value.contains("****")
            || value.contains("\u{2022}\u{2022}")
            || value.trim() == "[redacted]"
    }
    fn walk(value: &Value) -> bool {
        match value {
            Value::Object(object) => {
                // Header pair shape (`{name, value}` and its
                // param/type/label + val/values spellings): export
                // masks every pair value, credential-named or not.
                let pair_name_field = object.iter().any(|(key, slot)| {
                    crate::credential_pair_name_field(key) && slot.as_str().is_some()
                });
                let pair_value_masked = object.iter().any(|(key, slot)| {
                    crate::credential_pair_value_field(key)
                        && (slot.as_str().is_some_and(placeholder)
                            || slot.as_array().is_some_and(|rows| {
                                rows.iter()
                                    .any(|row| row.as_str().is_some_and(placeholder))
                            }))
                });
                if pair_name_field && pair_value_masked {
                    return true;
                }
                object.iter().any(|(key, slot)| {
                    let normalized: String = key
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .flat_map(|c| c.to_lowercase())
                        .collect();
                    let context = credential_shaped_name(key)
                        || normalized.contains("proxyurl")
                        || normalized.ends_with("url");
                    (context && slot.as_str().is_some_and(placeholder)) || walk(slot)
                })
            }
            Value::Array(rows) => rows.iter().any(walk),
            Value::String(value) =>
                value.trim() == "[redacted]" || value.contains("****@"),
            _ => false,
        }
    }
    match serde_json::from_str::<Value>(text) {
        Ok(value) => walk(&value),
        Err(_) => text.trim() == "[redacted]",
    }
}

/// Credential material inside a URL: userinfo password, whole
/// userinfo, credential-shaped query/fragment parameter values
/// (`?api_key=…`, `#access_token=…`, `?sig=…`), percent-decoded
/// spellings, and the full URL when any of those are present (a
/// model echoing the URL verbatim must mask even when it never
/// splits the credential out).
fn url_secret_material(url: &str, out: &mut Vec<String>) {
    let mut found = false;
    if let Some((_, rest)) = url.split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if let Some((userinfo, _)) = authority.rsplit_once('@') {
            if !userinfo.is_empty() {
                found = true;
                out.push(userinfo.to_string());
                let decoded_userinfo = crate::percent_decode(userinfo, false);
                if decoded_userinfo != userinfo {
                    out.push(decoded_userinfo);
                }
                // The username alone is credential material too
                // (proxy usernames are often the token itself).
                let username = userinfo.split(':').next().unwrap_or("");
                if !username.is_empty() {
                    out.push(username.to_string());
                    let decoded = crate::percent_decode(username, false);
                    if decoded != username {
                        out.push(decoded);
                    }
                }
                if let Some((_, password)) = userinfo.split_once(':') {
                    if !password.is_empty() {
                        out.push(password.to_string());
                        let decoded = crate::percent_decode(password, false);
                        if decoded != password {
                            out.push(decoded);
                        }
                    }
                }
            }
        }
    }
    // Token-like path segments (webhook URLs carry the credential
    // in the path: `/services/T12345678/B87654321/<token>`).
    if let Some((_, rest)) = url.split_once("://") {
        let path = rest
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .split_once('/')
            .map(|(_, path)| path)
            .unwrap_or("");
        for segment in path.split('/') {
            let decoded = crate::percent_decode(segment, false);
            if crate::token_like_url_segment(&decoded) {
                found = true;
                out.push(segment.to_string());
                if decoded != segment {
                    out.push(decoded.clone());
                }
                // Bot-token shape glued to a word prefix
                // (`bot123456789:AAE...`): seed the bare
                // colon token too.
                if let Some(colon) = decoded.find(':') {
                    let head = &decoded[..colon];
                    let digit_start = head
                        .rfind(|c: char| !c.is_ascii_digit())
                        .map(|at| at + 1)
                        .unwrap_or(0);
                    if digit_start > 0 && colon - digit_start >= 5 {
                        out.push(decoded[digit_start..].to_string());
                    }
                }
            }
        }
        // A base64 token containing `/` fragments across path
        // segments; seed token-like path suffixes whole so an
        // exact echo of the full token masks, not just fragments.
        let mut suffix = path;
        while let Some((_, rest)) = suffix.split_once('/') {
            suffix = rest;
            let decoded = crate::percent_decode(suffix, false);
            if crate::token_like_url_segment(&decoded) {
                found = true;
                out.push(suffix.to_string());
                if decoded != suffix {
                    out.push(decoded);
                }
            }
        }
    }
    for part in url.split(['?', '#']).skip(1) {
        let part = part.split('#').next().unwrap_or(part);
        for pair in part.split(['&', ';']) {
            // A bare token (`#<token>`, `?<token>`) or a token-like
            // value under an innocuous name (`?x=<token>`) seeds
            // exactly like a credential-named parameter.
            let (name, value) = match pair.split_once('=') { Some((name, value)) => (name, value.trim()),
                None => ("", pair.trim()),
            };
            if value.is_empty() {
                continue;
            }
            let decoded = crate::percent_decode(value, true);
            let named = credential_shaped_name(& crate::percent_decode(name.trim(), true));
            if !named && !crate::token_like_url_segment(&decoded) {
                continue;
            }
            found = true;
            out.push(value.to_string());
            if decoded != value {
                out.push(decoded);
            }
            for segment in value.split('/') {
                let segment = crate::percent_decode(segment, true);
                if crate::token_like_url_segment(&segment) {
                    out.push(segment);
                }
            }
        }
    }
    if found {
        out.push(url.to_string());
    }
}

/// Credential material inside one header value: the whole value,
/// the bare credential behind a scheme (`Bearer <token>`,
/// `Basic <base64>` plus its decoded password), cookie pair
/// values, and URL material when the value is a URL. Seeding only
/// the whole `Bearer …` string left the bare token echoable.
fn header_secret_material(name: &str, value: &str, out: &mut Vec<String>) {
    let value = value.trim().trim_matches(|c| c == '`');
    if value.is_empty() {
        return;
    }
    out.push(value.to_string());
    // Wrapper spellings (`Bearer <…>`, `[…]`, `(…)`, `!…`,
    // quoted) seed the bare credential inside, not only the
    // wrapped whole.
    let unwrap_token = |token: &str| -> String {
        token
            .trim()
            .trim_start_matches(|c| {
                matches!(c, '"' | '\'' | '`' | '<' | '(' | '[' | '{' | '!' | '#' | '~')
            })
            .trim_end_matches(|c| {
                matches!(c, '"' | '\'' | '`' | '>' | ')' | ']' | '}' | ',' | ';')
            })
            .to_string()
    };
    let unwrapped = unwrap_token(value);
    if unwrapped.len() >= 4 && unwrapped != value {
        out.push(unwrapped);
    }
    // Digest parameters: seed username and response bare, like
    // the credential behind a scheme, in every spelling
    // (`response="…"`, `response = '…'`, `username=<…>`).
    let lower = value.to_ascii_lowercase();
    for param in ["response", "username"] {
        let mut from = 0;
        while let Some(rel) = lower[from..].find(param) {
            let at = from + rel;
            from = at + param.len();
            let mut rest = value[at + param.len()..].trim_start();
            if !rest.starts_with('=') {
                continue;
            }
            rest = rest[1..].trim_start();
            let token: String = rest
                .chars()
                .take_while(|c| {
                    !c.is_ascii_whitespace() && !matches!(c, ',' | ';')
                })
                .collect();
            let proof = unwrap_token(&token);
            if proof.len() >= 4 {
                out.push(proof);
            }
        }
    }
    // Scheme credential: `Bearer …`, `Bearer\t…`, `Bearer: …`,
    // `Bearer=…`, `OAuth …`, `Signature …`, quoted/wrapped
    // scheme or credential included.
    let scheme_end = value
        .find(|c: char| c.is_ascii_whitespace() || matches!(c, ':' | '='))
        .unwrap_or(value.len());
    if scheme_end < value.len() {
        let scheme = unwrap_token(&value[..scheme_end]);
        let credential_raw = value[scheme_end..]
            .trim_start_matches(|c: char| {
                c.is_ascii_whitespace() || matches!(c, ':' | '=')
            });
        let credential_token: String = credential_raw
            .chars()
            .take_while(|c| !c.is_ascii_whitespace() && !matches!(c, ',' | ';'))
            .collect();
        let credential = unwrap_token(&credential_token);
        if credential.len() >= 4
            && !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphabetic() || c == '-')
        {
            out.push(credential.clone());
            if scheme.eq_ignore_ascii_case("basic") {
                use base64::Engine;
                if let Ok(bytes) =
                    base64::engine::general_purpose::STANDARD.decode(&credential)
                {
                    if let Ok(decoded) = String::from_utf8(bytes) {
                        if let Some((username, password)) = decoded.split_once(':') {
                            if !username.is_empty() {
                                out.push(username.to_string());
                            }
                            if !password.is_empty() {
                                out.push(password.to_string());
                            }
                        }
                        out.push(decoded);
                    }
                }
            }
        }
    }
    if name.to_ascii_lowercase().contains("cookie") || value.contains(';') {
        for part in value.split(';') {
            if let Some((_, cookie_value)) = part.trim().split_once('=') {
                let cookie_value = unwrap_token(cookie_value);
                if !cookie_value.is_empty() {
                    out.push(cookie_value);
                }
            }
        }
    }
    if value.contains("://") {
        url_secret_material(value, out);
    }
}

/// Secret-shaped string leaves of a free-form object (OAuth
/// provider_specific_data: clientSecret, workspace tokens, …).
/// Credential context propagates: every string leaf under a
/// credential-shaped key is seeded whatever its own field name
/// (`auth: {value: …}`, `tokens: […]`, `session: {id: …}`), except
/// pure shape metadata (`type`/`kind`/`scheme`) directly under it.
/// Every secret leaf of a pair value, scalar/array/object alike.
fn collect_pair_value(value: &Value, pair_name: &str, out: &mut Vec<String>) {
    match value {
        Value::String(text) => header_secret_material(pair_name, text, out),
        Value::Number(number) => {
            let text = number.to_string();
            if text.len() >= 4
                && !crate::credential_numeric_is_neighbour(pair_name)
            {
                out.push(text);
            }
        }
        Value::Array(rows) => {
            for row in rows {
                collect_pair_value(row, pair_name, out);
            }
        }
        Value::Object(map) => {
            for leaf in map.values() {
                collect_pair_value(leaf, pair_name, out);
            }
        }
        _ => {}
    }
}

fn collect_secret_leaves(value: &Value, out: &mut Vec<String>) {
    fn walk(value: &Value, in_context: bool, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                if let Some((pair_name, value_keys)) =
                    crate::credential_pair_values(map)
                {
                    // Pair values may be arrays/objects of
                    // secrets, and duplicate value fields are
                    // all credential slots.
                    for value_key in &value_keys {
                        if let Some(leaf) = map.get(value_key) {
                            collect_pair_value(leaf, &pair_name, out);
                        }
                    }
                }
                for (key, leaf) in map {
                    let shaped = credential_shaped_name(key);
                    let metadata = in_context
                        && !shaped
                        && leaf.as_str().is_some_and(|text| {
                            crate::credential_metadata_is_enum(key, text)
                        });
                    if !metadata && (in_context || shaped) {
                        if let Some(text) = leaf.as_str() {
                            header_secret_material(key, text, out);
                        } else if let Some(number) = leaf.as_number() {
                            // Numeric credential leaf
                            // (`password: {value: 123456}`) seeds
                            // like its string form; neighbours
                            // (`window`, `count`) do not.
                            let text = number.to_string();
                            if text.len() >= 4
                                && !crate::credential_numeric_is_neighbour(key)
                            {
                                out.push(text);
                            }
                        }
                    }
                    walk(leaf, in_context || shaped, out);
                }
            }
            Value::Array(rows) => {
                for row in rows {
                    if in_context {
                        if let Some(text) = row.as_str() {
                            header_secret_material("", text, out);
                        } else if let Some(number) = row.as_number() {
                            let text = number.to_string();
                            if text.len() >= 4 {
                                out.push(text);
                            }
                        }
                    }
                    walk(row, in_context, out);
                }
            }
            _ => {}
        }
    }
    walk(value, false, out);
}

/// Every credential value a stored document carries, for the
/// backup known-value backstop: credential-context leaves (the
/// same collector request seeding uses, so the surfaces cannot
/// diverge) plus URL userinfo/query material from any string.
/// Callers filter (length/placeholder) before exact masking.
pub(crate) fn known_credential_values(value: &Value) -> Vec<String> {
    let mut out = Vec::new();
    collect_secret_leaves(value, &mut out);
    fn walk(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for leaf in map.values() {
                    walk(leaf, out);
                }
            }
            Value::Array(rows) => {
                for row in rows {
                    walk(row, out);
                }
            }
            Value::String(text) if text.contains("://") => {
                url_secret_material(text, out);
            }
            _ => {}
        }
    }
    walk(value, &mut out);
    out
}

fn seed_gateway_and_provider_secrets(
    state: &AppState,
    headers: &HeaderMap,
    vault: &mut Vault,
    taken: &HashSet<String>,
) {
    // Every credential the gateway holds or the caller presented:
    // a model that echoes any of them (prompt injection, tool
    // result, upstream error) must meet a label, not a live secret.
    // Seeded labels are never restored.
    let mut gateway: Vec<String> = Vec::new();
    if let Some(key) = state.config.api_key.as_deref() {
        gateway.push(key.to_string());
    }
    if let Some(key) = crate::server::auth::inference_key_of(headers) {
        gateway.push(key);
    }
    if let Some(token) = crate::server::auth::session_token(headers) {
        gateway.push(token);
    }
    if let Some(key) = state.config.aa_api_key.as_deref() {
        gateway.push(key.to_string());
    }
    if let Some(password) = state.config.admin_password.as_deref() {
        gateway.push(password.to_string());
    }
    // The redaction vault's own key material: the environment
    // passphrase/raw key verbatim (both, whichever won precedence),
    // plus the unlocked key's hex/base64 spellings.
    for var in [VAULT_KEY_ENV, VAULT_PASSPHRASE_ENV] {
        if let Ok(value) = std::env::var(var) {
            if !value.trim().is_empty() {
                gateway.push(value);
            }
        }
    }
    if let Ok(store) = state.secret_redaction.vault.lock() {
        gateway.extend(store.key_encodings());
    }
    // Other dashboard API keys, not just the caller's.
    for entry in state.api_keys.list() {
        gateway.push(entry.key);
    }
    // Every inbound credential-shaped header (authorization,
    // x-api-key, cookie, x-session-token, …), not a fixed list.
    for (name, value) in headers.iter() {
        if credential_shaped_name(name.as_str()) {
            if let Ok(value) = value.to_str() {
                header_secret_material(name.as_str(), value, &mut gateway);
            }
        }
    }
    gateway.sort();
    gateway.dedup();
    let mut seeded: Vec<(String, String, usize)> = gateway
        .into_iter()
        .map(|secret| (secret, "gateway".to_string(), 4))
        .collect();

    let mut provider: Vec<String> = Vec::new();
    // omniroute.toml tuning carries the same api_key/base_url pair
    // as the credentials file; seeding only one leaked the other.
    for tuning in state.config.tuning.values() {
        if let Some(key) = tuning.api_key.as_deref() {
            if crate::config::is_usable_api_key(key) {
                header_secret_material("", key, &mut provider);
            }
        }
        if let Some(base) = tuning.base_url.as_deref() {
            url_secret_material(base, &mut provider);
        }
    }
    for credentials in state.config.credentials.values() {
        if let Some(key) = credentials.api_key.as_deref() {
            if crate::config::is_usable_api_key(key) {
                header_secret_material("", key, &mut provider);
            }
        }
        if let Some(base) = credentials.base_url.as_deref() {
            url_secret_material(base, &mut provider);
        }
    }
    state.provider_connections.with_connections(|connections| {
        for connection in connections {
            if let Some(key) = connection.api_key.as_deref() {
                if crate::config::is_usable_api_key(key) {
                    header_secret_material("", key, &mut provider);
                }
            }
            for token in [
                connection.oauth.access_token.as_deref(),
                connection.oauth.refresh_token.as_deref(),
                connection.oauth.id_token.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                header_secret_material("", token, &mut provider);
            }
            if let Some(data) = &connection.oauth.provider_specific_data {
                collect_secret_leaves(data, &mut provider);
            }
            for url in [connection.proxy_url.as_deref(), connection.base_url.as_deref(),]
                .into_iter()
                .flatten()
            {
                url_secret_material(url, &mut provider);
            }
        }
    });
    // Per-connection custom header values (extras sidecar): these
    // routinely carry upstream API keys.
    for extras in state.provider_connections.all_extras() {
        for header in extras.headers {
            header_secret_material(&header.name, &header.value, &mut provider);
        }
    }
    provider.sort();
    provider.dedup();
    seeded.extend(
        provider
            .into_iter()
            .map(|secret| (secret, "provider".to_string(), 4)),
    );
    // Free-lane session ids the gateway itself holds (warm set,
    // conversation memo, warm-refusal keys), whatever their shape:
    // the shape detector only knows the official `ses_` form, so a
    // non-official warm id echoed by a model leaked. Exact known
    // ids seed short.
    seeded.extend(
        crate::opencode_free::all_session_ids()
            .into_iter()
            .map(|session| (session, "provider".to_string(), 5)),
    );

    // Proxy/egress credentials: stored proxies (password, relay
    // token, URL userinfo), the settings egress URL, the free-lane
    // proxy pool, and every live pool entry/pin URL.
    let mut proxy: Vec<String> = Vec::new();
    for record in state.proxies.all_unmasked() {
        for secret in [record.username,record.password, record.relay_token].into_iter().flatten() {
            proxy.push(secret);
        }
        url_secret_material(&record.url, &mut proxy);
    }
    if let Some(url) = state.settings().proxy_defaults.egress_proxy_url.as_deref() {
        url_secret_material(url, &mut proxy);
    }
    for url in &state.config.opencode_free_proxy_pool {
        url_secret_material(url, &mut proxy);
    }
    if let Ok(pool) = state.proxy_pool.read() {
        for url in pool.entry_urls() {
            url_secret_material(&url, &mut proxy);
        }
    }
    proxy.sort();
    proxy.dedup();
    seeded.extend(
        proxy
            .into_iter()
            .map(|secret| (secret, "proxy".to_string(), 4)),
    );
    seed_known_secrets(vault, seeded, taken);
}

/// Mask one inbound JSON body in place. `Err` is the block-mode refusal
/// (types/counts only — the secret is never echoed back).
#[allow(clippy::result_large_err)]
pub fn mask_request(
    state: &AppState,
    headers: &HeaderMap,
    body: &mut Value,
    inject_note: bool,
) -> Result<Option<MaskOutcome>, ApiError> {
    let key_id = crate::server::auth::inference_key_of(headers)
        .and_then(|k| state.api_keys.by_key(&k))
        .map(|e| e.id);
    let (cfg, enabled, mode) = state.secret_redaction.effective(key_id.as_deref());
    if !enabled || mode == "off" {
        return Ok(None);
    }
    let owner = key_id.as_deref().unwrap_or("");
    // Persistent entries only ever exist for vault mode: placeholder and
    // block must not leave a restorable copy behind.
    let persistent = cfg.storage == "encrypted" && mode == "vault";
    let mut vault = Vault {
        random_labels: cfg.storage == "encrypted",
        ..Default::default()
    };
    let mut vault_unlocked = false;
    if persistent {
        let mut store = state
            .secret_redaction
            .vault
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match store.snapshot(owner, now_secs()) {
            Some(entries) => {
                vault.entries = entries;
                vault_unlocked = true;
            }
            None => {
                // Fail closed: masking below still happens and this
                // request restores from RAM, but nothing is persisted
                // and earlier labels cannot restore. Never a plaintext
                // fallback, never an unmasked secret.
                tracing::warn!(
                    error = store.error.as_deref().unwrap_or("no vault key configured"),
                    "secret-redaction vault unavailable; masking without persistence"
                );
            }
        }
    }
    let seeded = vault.entries.len();
    let taken = existing_labels(body);
    seed_gateway_and_provider_secrets(state, headers, &mut vault, &taken);
    mask_value(body, &cfg, &mut vault, &taken);
    if !vault.entries.is_empty() {
        exact_mask_value(body, &mut vault);
    }
    let detected = !vault.kinds.is_empty();
    if detected {
        state.secret_redaction.record_detections(&vault.kinds);
    }
    if mode == "block" && detected {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for kind in &vault.kinds {
            *counts.entry(kind.as_str()).or_insert(0) += 1;
        }
        let summary: Vec<String> = counts
            .iter()
            .map(|(kind, n)| format!("{kind}×{n}"))
            .collect();
        return Err(ApiError::new(
            400,
            format!(
                "secret redaction (block mode): request refused, it contains {} detected secret(s): {}. Remove the secret or switch the redaction mode.",
                vault.kinds.len(),
                summary.join(", ")
            ),
        ));
    }
    if persistent && vault_unlocked && !vault.minted.is_empty() {
        let mut store = state
            .secret_redaction
            .vault
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Err(e) = store.upsert(owner, &vault.minted, cfg.vault_ttl_hours, now_secs()) {
            tracing::error!(error = %e,
                "failed to seal secret-redaction vault; labels restore for this request only");
        }
    }
    // The note is for a model reading a conversation; passthrough,
    // search and raw surfaces have no conversation to annotate (and an
    // embeddings `input` array must never gain a system object).
    if inject_note && detected {
        inject_model_note(body, model_note(&cfg, &mode));
    }
    Ok(Some(MaskOutcome {
        restore: mode == "vault" && cfg.storage != "lossy",
        restore_tool_args: cfg.restore_tool_args,
        output_cfg: Some(cfg.clone()),
        request_masked: detected || seeded > 0,
        exact_only: false,
        vault,
    }))
}

fn restore_value(value: &mut Value, outcome: &MaskOutcome, in_tool_args: bool) {
    if !outcome.restore {
        return;
    }
    match value {
        Value::String(s) => {
            if !in_tool_args || outcome.restore_tool_args {
                *s = outcome.vault.restore_text(s);
            }
        }
        Value::Array(rows) => {
            for row in rows {
                restore_value(row, outcome, in_tool_args);
            }
        }
        Value::Object(object) => {
            // Anthropic tool_use blocks carry arguments under `input`;
            // read the type before the mutable iteration borrows `object`.
            let is_tool_use =
                object.get("type").and_then(Value::as_str) == Some("tool_use");
            // A masked secret-as-key restores like a value (seeded
            // labels are never_restore, so they stay masked).
            let renames: Vec<String> = object
                .keys()
                .filter(|key| outcome.vault.restore_text(key) != **key)
                .cloned()
                .collect();
            for key in renames {
                let restored = outcome.vault.restore_text(&key);
                if !object.contains_key(&restored) {
                    if let Some(slot) = object.remove(&key) {
                        object.insert(restored, slot);
                    }
                }
            }
            for (key, slot) in object.iter_mut() {
                // Tool-call argument payloads across the wire shapes:
                // OpenAI `function.arguments`, Responses `arguments`,
                // Anthropic `input` under a tool_use block.
                let tool_args = in_tool_args
                    || key == "arguments"
                    || (key == "input" && is_tool_use);
                restore_value(slot, outcome, tool_args);
            }
        }
        _ => {}
    }
}

/// Wrap a handler response so labels are restored in the final answer.
/// Error bodies keep labels (a restored secret in an error would land in
/// client logs).
///
/// Streaming is the hard case: a label the model echoes will usually be
/// split across token deltas (`[SECRET:open` + `ai:1]`), so restoring per
/// SSE event would almost never match. The stream transform therefore
/// reassembles delta text (OpenAI `choices[].delta.content`, Anthropic
/// `text_delta`, Responses `output_text.delta`), holds back any suffix
/// that is a proper prefix of a label, and redistributes the safe text
/// into the queued events — clients concatenate deltas, so putting the
/// safe text in the first queued event and empty strings in the rest is
/// invisible. Tool-argument deltas flush pending text first and pass
/// through labelled when tool-call restore is turned off.
///
/// Bounds for response transformation (ERIS1-04). The buffer cap
/// matches the request body cap (`DEFAULT_MAX_BODY_BYTES`, 32MiB):
/// a whole-body or single-event buffer larger than anything the
/// gateway accepts inbound is refused instead of wedging memory.
/// The decoded-feed cap bounds one frame's expansion (a zip bomb
/// in a single frame); long streams stay legal because the cap is
/// per feed, not per response. The holdback cap is the hard stop
/// for a suspect unterminated secret suffix (ERIS1-13): beyond it
/// the stream fails closed rather than emitting the tail verbatim
/// or holding without bound. Channel and output-entry caps bound
/// per-stream state a crafted provider can otherwise grow forever.
const MAX_RESPONSE_BUFFER_BYTES: usize = 32 * 1024 * 1024;
const MAX_DECODED_FEED_BYTES: usize = 16 * 1024 * 1024;
const MAX_STREAM_HOLDBACK_BYTES: usize = 256 * 1024;
const MAX_STREAM_CHANNELS: usize = 1024;
const MAX_OUTPUT_VAULT_ENTRIES: usize = 8192;

#[derive(Clone, Copy)]
struct RestoreLimits {
    buffer_bytes: usize,
    decoded_feed_bytes: usize,
    holdback_bytes: usize,
    channels: usize,
    output_entries: usize,
}

impl Default for RestoreLimits {
    fn default() -> Self {
        Self {
            buffer_bytes: MAX_RESPONSE_BUFFER_BYTES,
            decoded_feed_bytes: MAX_DECODED_FEED_BYTES,
            holdback_bytes: MAX_STREAM_HOLDBACK_BYTES,
            channels: MAX_STREAM_CHANNELS,
            output_entries: MAX_OUTPUT_VAULT_ENTRIES,
        }
    }
}

/// Streaming body decoder for encoded upstream replies. An encoded
/// body used to bypass output masking entirely: gzip the secret
/// and it sailed through. Decode, mask, send identity.
enum BodyDecoder {
    Gzip(flate2::write::MultiGzDecoder<Vec<u8>>),
    Deflate(flate2::write::ZlibDecoder<Vec<u8>>),
    Brotli(Box<brotli::DecompressorWriter<Vec<u8>>>),
}

impl BodyDecoder {
    /// Decode one frame, refusing expansion past `cap`. Input is
    /// fed in small slices and drained after each, so the cap is
    /// checked before a bomb frame has fully expanded into memory
    /// (one slice's expansion is the transient overshoot).
    fn feed(&mut self, chunk: &[u8], cap: usize) -> std::io::Result<Vec<u8>> {
        use std::io::Write;
        let mut out = Vec::new();
        for slice in chunk.chunks(4096) {
            match self {
                Self::Gzip(d) => d.write_all(slice)?,
                Self::Deflate(d) => d.write_all(slice)?,
                Self::Brotli(d) => d.write_all(slice)?,
            }
            let drained = match self {
                Self::Gzip(d) => std::mem::take(d.get_mut()),
                Self::Deflate(d) => std::mem::take(d.get_mut()),
                Self::Brotli(d) => std::mem::take(d.get_mut()),
            };
            if out.len() + drained.len() > cap {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "decoded upstream frame exceeds secret-redaction buffer cap; refusing to forward uninspected",
                ));
            }
            out.extend_from_slice(&drained);
        }
        Ok(out)
    }

    fn finish(self, cap: usize) -> std::io::Result<Vec<u8>> {
        let tail = match self {
            Self::Gzip(d) => d.finish(),
            Self::Deflate(d) => d.finish(),
            Self::Brotli(d) => d.into_inner().map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "brotli decode failed")
            }),
        }?;
        if tail.len() > cap {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "decoded upstream tail exceeds secret-redaction buffer cap; refusing to forward uninspected",
            ));
        }
        Ok(tail)
    }
}

/// Exact known-secret masking on raw bytes (non-text bodies: audio,
/// file downloads). Pattern detection is text-only, but a known
/// gateway/provider/proxy secret must not ride out inside a binary
/// body either. Labels are never restored into binary.
fn exact_mask_bytes(bytes: &[u8], vault: &Vault) -> Vec<u8> {
    let mut out = bytes.to_vec();
    for (label, secret) in &vault.entries {
        if secret.len() < 4 {
            continue;
        }
        let needle = secret.as_bytes();
        let mut masked = Vec::with_capacity(out.len());
        let mut at = 0;
        while at < out.len() {
            if out[at..].starts_with(needle) {
                masked.extend_from_slice(label.as_bytes());
                at += needle.len();
            } else {
                masked.push(out[at]);
                at += 1;
            }
        }
        out = masked;
    }
    out
}

/// End offset (exclusive) of the first complete SSE event in
/// `text`, honouring LF, CRLF and CR blank lines. Splitting only
/// on `\n\n` buffered a CRLF stream whole and then judged it as
/// one malformed event — verbatim, secrets included.
fn sse_event_boundary(text: &str) -> Option<usize> {
    let mut best: Option<usize> = None;
    for sep in ["\n\n", "\r\n\r\n", "\r\r", "\n\r\n", "\r\n\n"] {
        if let Some(at) = text.find(sep) {
            let end = at + sep.len();
            best = Some(best.map_or(end, |b| b.min(end)));
        }
    }
    best
}

pub fn restore_response(response: Response, outcome: MaskOutcome) -> Response {
    restore_response_with_limits(response, outcome, RestoreLimits::default())
}

fn restore_response_with_limits(
    response: Response,
    outcome: MaskOutcome,
    limits: RestoreLimits,
) -> Response {
    if outcome.output_cfg.is_none()
        && !outcome.exact_only
        && (!outcome.restore || outcome.vault.is_empty())
    {
        return response;
    }
    let status = response.status();
    let outcome = if status.is_client_error() || status.is_server_error() {
        if outcome.vault.never_restore.is_empty() {
            return response;
        }
        MaskOutcome {
            restore: false,
            output_cfg: None,
            exact_only: true,
            ..outcome
        }
    } else {
        outcome
    };
    let (mut parts, body) = response.into_parts();
    // The body length changes under restore; a stale content-length would
    // truncate or hang the client.
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    let content_type = parts
        .headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let is_sse = content_type.contains("text/event-stream");
    let textual = is_sse
        || content_type.contains("json")
        || content_type.starts_with("text/");
    // Encoded and non-text bodies used to bypass masking wholesale.
    // Now: gzip/deflate/br decode-mask-identity; non-text gets exact
    // known-secret byte masking; an encoding we cannot decode
    // fails closed instead of leaking.
    let encoding = parts
        .headers
        .get(axum::http::header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_ascii_lowercase());
    let decoder = match encoding.as_deref() {
        None | Some("") | Some("identity") => None,
        Some("gzip") | Some("x-gzip") => Some(BodyDecoder::Gzip(
            flate2::write::MultiGzDecoder::new(Vec::new()),
        )),
        Some("deflate") => Some(BodyDecoder::Deflate(
            flate2::write::ZlibDecoder::new(Vec::new(),)
        )),
        Some("br") => Some(BodyDecoder::Brotli(Box::new(
            brotli::DecompressorWriter::new(Vec::new(), 4096),
        ))),
        Some(other) => {
            let mut error = ApiError::new(
                502,
                format!(
                    "upstream used content-encoding '{other}', which secret redaction cannot inspect; refusing to forward unmasked"
                ),
            );
            error.code = "upstream_invalid_response".to_string();
            return error.into_response();
        }
    };
    if decoder.is_some() {
        parts.headers.remove(axum::http::header::CONTENT_ENCODING);
    }
    let binary = !textual;
    // Output masking runs in its own vault seeded with the request
    // entries: a known secret masks to its request label (and
    // restores back), a new model-emitted secret mints a label only
    // this vault knows, so restore can never resurrect it.
    let out_vault = Vault {
        entries: outcome.vault.entries.clone(),
        random_labels: outcome.vault.random_labels,
        never_restore: outcome.vault.never_restore.clone(),
        ..Default::default()
    };
    let outcome = Arc::new(outcome);
    let stream = futures::stream::unfold(
        RestoreState {
            body,
            raw_pending: String::new(),
            queue: Vec::new(),
            pending: Vec::new(),
            templates: Vec::new(),
            outbox: std::collections::VecDeque::new(),
            done: false,
            out_vault,
            decoder,
            binary,
            byte_pending: Vec::new(),
            limits,
            failed: None,
            queued_bytes: 0,
            template_bytes: 0,
        },
        move |mut st| {
            let outcome = Arc::clone(&outcome);
            async move {
                use http_body_util::BodyExt;
                loop {
                    if let Some(chunk) = st.outbox.pop_front() {
                        return Some((Ok::<_, axum::Error>(chunk), st));
                    }
                    if let Some(message) = st.failed.take() {
                        // Fail closed (ERIS1-04/13): already-safe
                        // chunks drained above; the suspect or
                        // over-cap remainder never emits verbatim.
                        st.done = true;
                        return Some((
                            Err(axum::Error::new(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                message,
                            ))),
                            st,
                        ));
                    }
                    if st.done {
                        return None;
                    }
                    if is_sse && !st.binary {
                        if let Some(end) = sse_event_boundary(&st.raw_pending) {
                            let event: String = st.raw_pending.drain(..end).collect();
                            st.ingest_event(&event, &outcome);
                            continue;
                        }
                    }
                    match st.body.frame().await {
                        Some(Ok(frame)) => {
                            if let Ok(data) = frame.into_data() {
                                let decoded = match &mut st.decoder {
                                    Some(decoder) => match decoder
                                        .feed(&data, st.limits.decoded_feed_bytes)
                                    {
                                        Ok(bytes) => bytes,
                                        Err(e) => {
                                            st.done = true;
                                            return Some((Err(axum::Error::new(e)), st));
                                        }
                                    },
                                    None => data.to_vec(),
                                };
                                if st.binary {
                                    if st.byte_pending.len() + decoded.len()
                                        > st.limits.buffer_bytes
                                    {
                                        st.failed = Some(
                                            "upstream binary body exceeds secret-redaction buffer cap; refusing to forward uninspected"
                                                .to_string(),
                                        );
                                        continue;
                                    }
                                    st.byte_pending.extend_from_slice(&decoded);
                                    // Hold back a tail a split secret
                                    // could still complete in.
                                    let hold = st
                                        .out_vault
                                        .entries
                                        .iter()
                                        .map(|(_, s)| s.len())
                                        .max()
                                        .unwrap_or(0)
                                        .saturating_sub(1);
                                    if st.byte_pending.len() > hold {
                                        // Emit only a prefix no known
                                        // secret crosses: a secret
                                        // straddling the boundary stays
                                        // pending whole, so its tail can
                                        // never leak unmasked next pass.
                                        let mut emit = st.byte_pending.len() - hold;
                                        for (_, secret) in &st.out_vault.entries {
                                            if secret.len() < 4 {
                                                continue;
                                            }
                                            let needle = secret.as_bytes();
                                            let mut at = 0;
                                            while at + needle.len()
                                                <= st.byte_pending.len()
                                            {
                                                if st.byte_pending[at..]
                                                    .starts_with(needle)
                                                {
                                                    if at < emit
                                                        && at + needle.len() > emit
                                                    {
                                                        emit = at;
                                                    }
                                                    at += needle.len();
                                                } else {
                                                    at += 1;
                                                }
                                            }
                                        }
                                        if emit > 0 {
                                            let masked = exact_mask_bytes(
                                                &st.byte_pending[..emit],
                                                &st.out_vault,
                                            );
                                            st.outbox
                                                .push_back(bytes::Bytes::from(masked));
                                            st.byte_pending.drain(..emit);
                                        }
                                    }
                                } else {
                                    // Whole-body buffering (non-SSE)
                                    // and single-event buffering
                                    // (SSE without a boundary inside
                                    // the cap) are bounded; complete
                                    // SSE events already in the
                                    // buffer may still drain.
                                    let over = if is_sse
                                        && st.raw_pending.len() + decoded.len()
                                            > st.limits.buffer_bytes
                                    {
                                        let mut probe = st.raw_pending.clone();
                                        probe.push_str(&String::from_utf8_lossy(&decoded));
                                        sse_event_boundary(&probe)
                                            .is_none_or(|end| end > st.limits.buffer_bytes)
                                    } else if is_sse {
                                        false
                                    } else {
                                        st.raw_pending.len() + decoded.len()
                                            > st.limits.buffer_bytes
                                    };
                                    if over {
                                        st.failed = Some(
                                            "upstream body exceeds secret-redaction buffer cap; refusing to forward uninspected"
                                                .to_string(),
                                        );
                                        continue;
                                    }
                                    st.raw_pending
                                        .push_str(&String::from_utf8_lossy(&decoded));
                                }
                            }
                        }
                        Some(Err(e)) => {
                            st.done = true;
                            return Some((Err(axum::Error::new(e)), st));
                        }
                        None => {
                            st.done = true;
                            if let Some(decoder) = st.decoder.take() {
                                match decoder.finish(st.limits.decoded_feed_bytes) {
                                    Ok(tail) => {
                                        if st.binary {
                                            if st.byte_pending.len() + tail.len()
                                                > st.limits.buffer_bytes
                                            {
                                                st.failed = Some(
                                                    "upstream binary body exceeds secret-redaction buffer cap; refusing to forward uninspected"
                                                        .to_string(),
                                                );
                                            } else {
                                                st.byte_pending.extend_from_slice(&tail);
                                            }
                                        } else if st.raw_pending.len() + tail.len()
                                            > st.limits.buffer_bytes
                                            && !is_sse
                                        {
                                            st.failed = Some(
                                                "upstream body exceeds secret-redaction buffer cap; refusing to forward uninspected"
                                                    .to_string(),
                                            );
                                        } else {
                                            st.raw_pending.push_str(
                                                &String::from_utf8_lossy(&tail)
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        return Some((Err(axum::Error::new(e)), st));
                                    }
                                }
                            }
                            if st.binary {
                                if !st.byte_pending.is_empty() {
                                    let masked = exact_mask_bytes(
                                        &st.byte_pending,
                                        &st.out_vault
                                    );
                                    st.byte_pending.clear();
                                    st.outbox.push_back(bytes::Bytes::from(masked));
                                }
                            } else if is_sse {
                                if !st.raw_pending.is_empty() {
                                    let event = std::mem::take(&mut st.raw_pending);
                                    st.ingest_event(&event, &outcome);
                                }
                                st.flush(&outcome);
                            } else if !st.raw_pending.is_empty() {
                                let text = std::mem::take(&mut st.raw_pending);
                                let transformed =
                                    transform_json_body(&text, &outcome, &mut st.out_vault);
                                st.outbox.push_back(bytes::Bytes::from(transformed));
                            }
                            st.check_limits();
                        }
                    }
                }
            }
        },
    );
    Response::from_parts(parts, axum::body::Body::from_stream(stream))
}

/// One text-bearing delta slot in an SSE event. A single event can
/// carry several (content + reasoning, multiple tool calls, multiple
/// choices); each is its own channel with its own holdback, keyed by
/// choice/block/field identity so interleaved streams never merge.
#[derive(Clone)]
enum Slot {
    OpenAi {
        choice: usize,
        field: &'static str,
        call: Option<usize>,
    },
    Anthropic {
        field: &'static str,
    },
    Responses,
    Gemini {
        candidate: usize,
        part: usize,
    },
}

#[derive(Clone)]
struct Channel {
    key: String,
    slot: Slot,
    tool_args: bool,
}

struct Queued {
    prefix: String,
    json: Value,
    channels: Vec<Channel>,
}

struct RestoreState {
    body: axum::body::Body,
    raw_pending: String,
    queue: Vec<Queued>,
    /// Held (not yet safe to emit) text per channel, in first-seen order.
    pending: Vec<(Channel, String)>,
    /// Last event seen per channel, to synthesize a carrier event at
    /// flush when held text remains but its events already drained.
    /// The trailing size is the source event length, for buffer
    /// accounting without re-serializing the template.
    templates: Vec<(Channel, String, Value, usize)>,
    outbox: std::collections::VecDeque<bytes::Bytes>,
    done: bool,
    out_vault: Vault,
    decoder: Option<BodyDecoder>,
    binary: bool,
    byte_pending: Vec<u8>,
    limits: RestoreLimits,
    /// Fail-closed stream error, emitted after already-safe
    /// outbox chunks drain (ERIS1-04/13).
    failed: Option<String>,
    /// Source bytes of queued events not yet drained.
    queued_bytes: usize,
    /// Source bytes of retained channel templates.
    template_bytes: usize,
}

impl RestoreState {
    fn ingest_event(&mut self, event: &str, outcome: &MaskOutcome) {
        self.ingest_event_inner(event, outcome);
        self.check_limits();
    }

    /// Bounded per-stream state (ERIS1-04): queued events, held
    /// channel text, retained templates, and minted output-vault
    /// entries may not grow without limit behind a crafted or
    /// stuck provider stream.
    fn check_limits(&mut self) {
        if self.failed.is_some() {
            return;
        }
        let pending_bytes: usize = self.pending.iter().map(|(_, text)| text.len()).sum();
        if self.queued_bytes + pending_bytes + self.template_bytes > self.limits.buffer_bytes {
            self.failed = Some(
                "upstream stream exceeds secret-redaction buffer cap; refusing to forward uninspected"
                    .to_string(),
            );
        } else if self.out_vault.entries.len() > self.limits.output_entries
            || self.out_vault.kinds.len() > self.limits.output_entries
        {
            self.failed = Some(
                "upstream stream exceeds secret-redaction output vault cap; refusing to forward uninspected"
                    .to_string(),
            );
        }
    }

    fn ingest_event_inner(&mut self, event: &str, outcome: &MaskOutcome) {
        let (prefix, data) = split_sse_event(event);
        let Some(data) = data else {
            self.flush(outcome);
            // Comment/keepalive or malformed framing: mask known
            // and shaped secrets instead of forwarding verbatim.
            let masked =
                transform_output_text(event, outcome, &mut self.out_vault, false);
            self.outbox.push_back(bytes::Bytes::from(masked));
            return;
        };
        if data.trim() == "[DONE]" {
            self.flush(outcome);
            self.outbox.push_back(bytes::Bytes::from(event.to_string()));
            return;
        }
        let Ok(json) = serde_json::from_str::<Value>(&data) else {
            self.flush(outcome);
            // Malformed JSON data: the old verbatim forward was a
            // masking bypass with extra steps.
            let masked =
                transform_output_text(event, outcome, &mut self.out_vault, false);
            self.outbox.push_back(bytes::Bytes::from(masked));
            return;
        };
        let slots = extract_delta_slots(&json);
        if slots.is_empty() {
            self.flush(outcome);
            // Terminal/complete events (output_item.done with full
            // arguments, message_stop payloads) can carry labels
            // and model-emitted secrets too; mask then restore
            // structurally, honouring the tool-args flag.
            let mut json = json;
            self.mask_structural(&mut json, outcome);
            self.outbox
                .push_back(bytes::Bytes::from(format!("{prefix}data: {json}\n\n")));
            return;
        }
        let mut channels = Vec::new();
        for (channel, text) in slots {
            match self.pending.iter_mut().find(|(c, _)| c.key == channel.key) {
                Some((_, held)) => held.push_str(&text),
                None => self.pending.push((channel.clone(), text)),
            }
            match self
                .templates
                .iter_mut()
                .find(|(c, _, _, _)| c.key == channel.key)
            {
                Some((_, p, j, size)) => {
                    self.template_bytes = self
                        .template_bytes
                        .saturating_sub(*size)
                        .saturating_add(event.len());
                    *p = prefix.clone();
                    *j = json.clone();
                    *size = event.len();
                }
                None => {
                    if self.templates.len() >= self.limits.channels {
                        self.failed = Some(
                            "upstream stream exceeds secret-redaction channel cap; refusing to forward uninspected"
                                .to_string(),
                        );
                        return;
                    }
                    self.template_bytes = self.template_bytes.saturating_add(event.len());
                    self.templates.push((
                        channel.clone(),
                        prefix.clone(),
                        json.clone(),
                        event.len(),
                    ));
                }
            }
            channels.push(channel);
        }
        self.queued_bytes = self.queued_bytes.saturating_add(event.len());
        self.queue.push(Queued {
            prefix,
            json,
            channels,
        });
        self.emit_safe(outcome);
    }

    fn mask_structural(&mut self, json: &mut Value, outcome: &MaskOutcome) {
        if outcome.output_cfg.is_none() && outcome.exact_only {
            exact_mask_value(json, &mut self.out_vault);
        }
        if let Some(cfg) = &outcome.output_cfg {
            let taken = existing_labels(json);
            mask_value(json, cfg, &mut self.out_vault, &taken);
            if !self.out_vault.entries.is_empty() {
                exact_mask_value(json, &mut self.out_vault);
            }
        }
        restore_value(json, outcome, false);
    }

    /// Emit queued events with every byte of per-channel pending text
    /// that cannot be the start of a split label/secret. Held suffixes
    /// stay pending for the next delta on that channel.
    fn emit_safe(&mut self, outcome: &MaskOutcome) {
        let mut distribution: Vec<(String, String)> = Vec::new();
        let mut any_safe = false;
        for (channel, held) in self.pending.iter_mut() {
            let (hold, suspect) = output_holdback(held, outcome, &self.out_vault);
            if suspect && hold > self.limits.holdback_bytes {
                // ERIS1-13: an unterminated suspect secret suffix
                // past the hard cap fails the stream closed. The
                // old caps drained the identifying head and then
                // emitted the tail verbatim; holding forever is
                // the opposite failure. Neither happens now.
                self.failed = Some(
                    "upstream stream holds an unterminated secret-shaped suffix past the secret-redaction holdback cap; refusing to forward uninspected"
                        .to_string(),
                );
                return;
            }
            let safe_len = held.len() - hold;
            if safe_len == 0 {
                continue;
            }
            any_safe = true;
            let safe: String = held.drain(..safe_len).collect();
            let restore = !channel.tool_args || outcome.restore_tool_args;
            let transformed =
                transform_output_text(&safe, outcome, &mut self.out_vault, restore);
            distribution.push((channel.key.clone(), transformed));
        }
        if !any_safe {
            return;
        }
        self.drain_queue(&distribution, outcome);
    }

    /// Emit everything queued plus any held text, restoring complete
    /// labels in whatever remains (a partial label at a flush
    /// boundary stays literal).
    fn flush(&mut self, outcome: &MaskOutcome) {
        if self.queue.is_empty() && self.pending.iter().all(|(_, t)| t.is_empty()) {
            self.pending.clear();
            return;
        }
        let mut distribution: Vec<(String, String)> = Vec::new();
        for (channel, held) in self.pending.iter_mut() {
            if held.is_empty() {
                continue;
            }
            let text = std::mem::take(held);
            let restore = !channel.tool_args || outcome.restore_tool_args;
            let transformed =
                transform_output_text(&text, outcome, &mut self.out_vault, restore);
            distribution.push((channel.key.clone(), transformed));
        }
        self.pending.clear();
        // Channels with held text but no queued carrier event (their
        // events drained while the suffix was held) get a synthetic
        // carrier from their last template, after the queued events.
        let queued_keys: Vec<String> = self
            .queue
            .iter()
            .flat_map(|q| q.channels.iter().map(|c| c.key.clone()))
            .collect();
        let orphaned: Vec<(String, String)> = distribution
            .iter()
            .filter(|(key, _)| !queued_keys.contains(key))
            .cloned()
            .collect();
        self.drain_queue(&distribution, outcome);
        for (key, text) in orphaned {
            if let Some((channel, prefix, template, _)) = self
                .templates
                .iter()
                .find(|(c, _, _, _)| c.key == key)
                .cloned()
            {
                let mut json = template;
                for (other, _) in extract_delta_slots(&json) {
                    set_slot_text(&mut json, &other.slot, "");
                }
                self.mask_structural(&mut json, outcome);
                set_slot_text(&mut json, &channel.slot, &text);
                self.outbox
                    .push_back(bytes::Bytes::from(format!("{prefix}data: {json}\n\n")));
            }
        }
    }

    fn drain_queue(&mut self, distribution: &[(String, String)], outcome: &MaskOutcome) {
        self.queued_bytes = 0;
        let mut used: Vec<String> = Vec::new();
        for item in std::mem::take(&mut self.queue) {
            let Queued {
                prefix,
                mut json,
                channels,
            } = item;
            // Blank the delta slots before the structural pass so it
            // judges only sibling fields; slot text was transformed
            // per channel already.
            for channel in &channels {
                set_slot_text(&mut json, &channel.slot, "");
            }
            self.mask_structural(&mut json, outcome);
            for channel in &channels {
                let text = if used.contains(&channel.key) {
                    ""
                } else {
                    used.push(channel.key.clone());
                    distribution
                        .iter()
                        .find(|(key, _)| *key == channel.key)
                        .map(|(_, text)| text.as_str())
                        .unwrap_or("")
                };
                set_slot_text(&mut json, &channel.slot, text);
            }
            self.outbox
                .push_back(bytes::Bytes::from(format!("{prefix}data: {json}\n\n")));
        }
    }
}

/// Every text-bearing delta slot in one SSE event, with its text.
/// Sibling fields (content beside reasoning, a second tool call, a
/// second choice) are separate channels — judging only the first
/// field let the rest pass verbatim, split secrets included.
fn extract_delta_slots(json: &Value) -> Vec<(Channel, String)> {
    let mut out: Vec<(Channel, String)> = Vec::new();
    let mut push = |key: String, slot: Slot, tool_args: bool, text: &str| {
        out.push((
            Channel {
                key,
                slot,
                tool_args,
            },
            text.to_string(),
        ));
    };
    if let Some(choices) = json.get("choices").and_then(Value::as_array) {
        for (choice, row) in choices.iter().enumerate() {
            if let Some(text) = row.get("text").and_then(Value::as_str) {
                push(
                    format!("oa:{choice}:text"),
                    Slot::OpenAi {
                        choice,
                        field: "text",
                        call: None,
                    },
                    false,
                    text,
                );
            }
            let Some(delta) = row.get("delta") else {
                continue;
            };
            for field in ["content", "reasoning_content", "reasoning", "refusal"] {
                if let Some(text) = delta.get(field).and_then(Value::as_str) {
                    push(
                        format!("oa:{choice}:{field}"),
                        Slot::OpenAi {
                            choice,
                            field: match field {
                                "content" => "content",
                                "reasoning_content" => "reasoning_content",
                                "reasoning" => "reasoning",
                                _ => "refusal",
                            },
                            call: None,
                        },
                        false,
                        text,
                    );
                }
            }
            if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for (call, entry) in calls.iter().enumerate() {
                    if let Some(args) = entry
                        .pointer("/function/arguments")
                        .and_then(Value::as_str)
                    {
                        let index = entry
                            .get("index")
                            .and_then(Value::as_u64)
                            .map(|i| i as usize)
                            .unwrap_or(call);
                        push(
                            format!("oa:{choice}:tool:{index}"),
                            Slot::OpenAi {
                                choice,
                                field: "arguments",
                                call: Some(call),
                            },
                            true,
                            args,
                        );
                    }
                }
            }
            if let Some(args) = delta
                .pointer("/function_call/arguments")
                .and_then(Value::as_str)
            {
                push(
                    format!("oa:{choice}:function_call"),
                    Slot::OpenAi {
                        choice,
                        field: "function_call.arguments",
                        call: None,
                    },
                    true,
                    args,
                );
            }
        }
        return out;
    }
    if let Some(candidates) = json.get("candidates").and_then(Value::as_array) {
        for (candidate, row) in candidates.iter().enumerate() {
            if let Some(parts) = row
                .pointer("/content/parts")
                .and_then(Value::as_array)
            {
                for (part, entry) in parts.iter().enumerate() {
                    if let Some(text) = entry.get("text").and_then(Value::as_str) {
                        push(
                            format!("gemini:{candidate}:{part}"),
                            Slot::Gemini { candidate, part },
                            false,
                            text,
                        );
                    }
                }
            }
        }
        return out;
    }
    if let Some(delta) = json.get("delta") {
        // Anthropic content_block_delta shapes.
        let block = json.get("index").and_then(Value::as_u64).unwrap_or(0);
        match delta.get("type").and_then(Value::as_str) {
            Some("text_delta") => {
                if let Some(text) = delta.get("text").and_then(Value::as_str) {
                    push(
                        format!("anthropic:{block}:text"),
                        Slot::Anthropic { field: "text" },
                        false,
                        text,
                    );
                }
                return out;
            }
            Some("thinking_delta") => {
                if let Some(text) = delta.get("thinking").and_then(Value::as_str) {
                    push(
                        format!("anthropic:{block}:thinking"),
                        Slot::Anthropic { field: "thinking" },
                        false,
                        text,
                    );
                }
                return out;
            }
            Some("input_json_delta") => {
                if let Some(text) = delta.get("partial_json").and_then(Value::as_str) {
                    push(
                        format!("anthropic:{block}:input_json"),
                        Slot::Anthropic {
                            field: "partial_json",
                        },
                        true,
                        text,
                    );
                }
                return out;
            }
            _ => {}
        }
        // Responses: {"type":"response.*.delta","delta":"…"} — output
        // text, reasoning summary/text, refusal, function arguments.
        if let Some(text) = delta.as_str() {
            let kind = json.get("type").and_then(Value::as_str).unwrap_or("");
            let item = json
                .get("item_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let output_index = json.get("output_index").and_then(Value::as_u64).unwrap_or(0);
            let content_index = json
                .get("content_index")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            push(
                format!("responses:{kind}:{item}:{output_index}:{content_index}"),
                Slot::Responses,
                kind == "response.function_call_arguments.delta",
                text,
            );
        }
    }
    out
}

fn set_slot_text(json: &mut Value, slot: &Slot, text: &str) {
    let target: Option<&mut Value> = match slot {
        Slot::OpenAi {
            choice,
            field,
            call,
        } => {
            let row = json
                .get_mut("choices")
                .and_then(Value::as_array_mut)
                .and_then(|rows| rows.get_mut(*choice));
            match (*field, call) {
                ("text", _) => row.and_then(|r| r.get_mut("text")),
                ("arguments", Some(call)) => row
                    .and_then(|r| r.get_mut("delta"))
                    .and_then(|d| d.get_mut("tool_calls"))
                    .and_then(Value::as_array_mut)
                    .and_then(|calls| calls.get_mut(*call))
                    .and_then(|entry| entry.get_mut("function"))
                    .and_then(|f| f.get_mut("arguments")),
                ("function_call.arguments", _) => row
                    .and_then(|r| r.get_mut("delta"))
                    .and_then(|d| d.get_mut("function_call"))
                    .and_then(|f| f.get_mut("arguments")),
                (field, _) => row
                    .and_then(|r| r.get_mut("delta"))
                    .and_then(|d| d.get_mut(field)),
            }
        }
        Slot::Anthropic { field } => json
            .get_mut("delta")
            .and_then(|d| d.get_mut(*field)),
        Slot::Responses => json.get_mut("delta"),
        Slot::Gemini { candidate, part } => json
            .get_mut("candidates")
            .and_then(Value::as_array_mut)
            .and_then(|rows| rows.get_mut(*candidate))
            .and_then(|row| row.get_mut("content"))
            .and_then(|content| content.get_mut("parts"))
            .and_then(Value::as_array_mut)
            .and_then(|parts| parts.get_mut(*part))
            .and_then(|entry| entry.get_mut("text")),
    };
    if let Some(slot) = target {
        *slot = Value::String(text.to_string());
    }
}

/// Longest suffix of `text` that is a proper prefix of some label: those
/// bytes may complete into a label with the next delta, so they wait.
fn partial_label_suffix(text: &str, outcome: &MaskOutcome) -> usize {
    let mut hold = 0;
    for (label, _) in &outcome.vault.entries {
        let max = label.len().saturating_sub(1).min(text.len());
        for len in (1..=max).rev() {
            if text.is_char_boundary(text.len() - len)
                && label.is_char_boundary(len)
                && text[text.len() - len..] == label[..len]
            {
                hold = hold.max(len);
                break;
            }
        }
    }
    hold
}

fn taken_labels(text: &str) -> HashSet<String> {
    label_spans(text)
        .into_iter()
        .map(|(start, end)| text[start..end].to_string())
        .collect()
}

/// Mask model-emitted secrets in reassembled delta text, then
/// restore the caller's own labels. Order matters: masking first
/// turns a known secret into its request label (restored straight
/// back) and a new secret into an output-only label (never
/// restored). The text is re-embedded into a JSON string by
/// `set_delta_text` via serde, so escaping is the serializer's job.
fn transform_output_text(
    text: &str,
    outcome: &MaskOutcome,
    out_vault: &mut Vault,
    restore: bool,
) -> String {
    let masked = match &outcome.output_cfg {
        Some(cfg) => {
            let before = out_vault.entries.len();
            let masked = out_vault.mask_text(text, cfg, &taken_labels(text));
            if out_vault.entries.len() > before {
                tracing::warn!(
                    count = out_vault.entries.len() - before,
                    "secret redaction: masked secret-shaped text in model output"
                );
            }
            masked
        }
        None if outcome.exact_only => out_vault.exact_mask_text(text),
        None => text.to_string(),
    };
    if restore && outcome.restore {
        outcome.vault.restore_text(&masked)
    } else {
        masked
    }
}

/// Bytes at the end of pending delta text that must wait for the
/// next delta before they can be judged: a split label, a split
/// known secret, the trailing token run (a secret split mid-token
/// has no whitespace boundary yet), an unterminated PEM block, a
/// credential keyword whose value may still be arriving, or a
/// detection that runs to the very end and may grow. Holding the
/// last token costs one word of stream lag; emitting it could leak
/// the first half of a split secret unmasked.
///
/// The suspect suffix (token run, unterminated PEM, detection to
/// the end) is held whole, with no cap here: the old caps drained
/// the identifying head and emitted the over-cap tail verbatim
/// (ERIS1-13). `emit_safe` enforces the hard cap on a suspect
/// suffix by failing the stream closed. The keyword window stays
/// bounded because a value still arriving past it is a token run
/// or a detection, both held whole above. Returns the hold and
/// whether it is a suspect suffix subject to the hard cap; split
/// labels and known-secret prefixes are bounded by the label or
/// secret itself and are not suspect.
fn output_holdback(text: &str, outcome: &MaskOutcome, out_vault: &Vault) -> (usize, bool) {
    let mut hold = partial_label_suffix(text, outcome);
    let mut suspect = false;
    if outcome.output_cfg.is_none() && !outcome.exact_only {
        return (hold, suspect);
    }
    // Proper prefix of a known secret.
    for (_, secret) in &out_vault.entries {
        let max = secret.len().saturating_sub(1).min(text.len());
        for len in (1..=max).rev() {
            if text.is_char_boundary(text.len() - len)
                && secret.is_char_boundary(len)
                && text[text.len() - len..] == secret[..len]
            {
                hold = hold.max(len);
                break;
            }
        }
    }
    if outcome.output_cfg.is_none() {
        return (hold.min(text.len()), suspect);
    }
    // Trailing token run (secret characters, no whitespace).
    let run = text
        .char_indices()
        .rev()
        .take_while(|(_, c)| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '~' | '+' | '/' | '=' | ':' | '@')
        })
        .last()
        .map(|(at, _)| text.len() - at)
        .unwrap_or(0);
    if run > hold {
        hold = run;
        suspect = true;
    }
    // Unterminated PEM block, header variants included
    // (dash count/spacing/separators, undashed line start).
    let lower = text.to_ascii_lowercase();
    if let Some(at) = lower.rfind("begin") {
        let suffix = &lower[at..];
        if (suffix.contains("private") || suffix.contains("secret"))
            && suffix.contains("key")
            && !suffix.contains("end")
        {
            if text.len() - at > hold {
                hold = text.len() - at;
                suspect = true;
            }
        }
    }
    // Credential keyword context whose value may still be arriving
    // (`api_key = ` in one delta, the value in the next).
    for trigger in [
        "password", "passwd", "pwd", "bearer", "api_key", "api-key", "apikey",
        "access_token", "auth_token", "client_secret", "secret_key",
        "authorization", "oauth", "signature", "session", "cookie",
    ] {
        if let Some(at) = lower.rfind(trigger) {
            let suffix = &lower[at..];
            if suffix.len() <= 1024
                && (suffix.contains(':')
                    || suffix.contains('=')
                    || suffix.starts_with("bearer ")
                    || suffix.contains(" is ")
                    || suffix.contains(" to "))
            {
                hold = hold.max(text.len() - at);
            }
        }
    }
    // A detection running to the end may grow with the next delta;
    // keep its context (assignment keyword) with it.
    if let Some(cfg) = &outcome.output_cfg {
        for detection in detect(text, &cfg.categories) {
            if detection.end >= text.len() {
                let from = detection.start.saturating_sub(64);
                let from = (0..=from)
                    .rev()
                    .find(|at| text.is_char_boundary(*at))
                    .unwrap_or(0);
                if text.len() - from > hold {
                    hold = text.len() - from;
                    suspect = true;
                }
            }
        }
    }
    (hold.min(text.len()), suspect)
}

fn split_sse_event(event: &str) -> (String, Option<String>) {
    let mut prefix = String::new();
    let mut data: Vec<&str> = Vec::new();
    for line in event.lines() {
        if let Some(rest) = line.strip_prefix("data:") {
            data.push(rest.trim_start());
        } else if !line.is_empty() {
            prefix.push_str(line);
            prefix.push('\n');
        }
    }
    if data.is_empty() {
        (prefix, None)
    } else {
        (prefix, Some(data.join("\n")))
    }
}

fn transform_json_body(text: &str, outcome: &MaskOutcome, out_vault: &mut Vault) -> String {
    match serde_json::from_str::<Value>(text) {
        Ok(mut value) => {
            let before = value.clone();
            if outcome.output_cfg.is_none() && outcome.exact_only {
                exact_mask_value(&mut value, out_vault);
            }
            if let Some(cfg) = &outcome.output_cfg {
                let taken = existing_labels(&value);
                mask_value(&mut value, cfg, out_vault, &taken);
                if !out_vault.entries.is_empty() {
                    exact_mask_value(&mut value, out_vault);
                }
            }
            restore_value(&mut value, outcome, false);
            // Untouched bodies keep their exact bytes (float
            // formatting, key order) — only a real mask/restore
            // reserializes.
            if value == before {
                text.to_string()
            } else {
                value.to_string()
            }
        }
        Err(_) => transform_output_text(text, outcome, out_vault, true),
    }
}

// ── HTTP surface ────────────────────────────────────────────────────────────

/// `GET /v1/security/secret-redaction`
pub async fn get_config(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    (axum::http::StatusCode::OK, axum::Json(state.secret_redaction.document()),).into_response()
}


/// Downgrade = weaker masking than before, in any dimension an
/// admin key could use to disarm the operator's redaction:
/// disabling, weaker mode (block > placeholder > vault > off;
/// placeholder never restores, vault restores into tool calls),
/// category off, per-key override weakening (effective compare),
/// restore_tool_args on, label_style generic->masked (reveals
/// secret fragments), vault TTL extension, storage change away
/// from encrypted/lossy toward a restorable form. Tightening and
/// no-ops stay admin-automatable.
fn redaction_downgrade(before: &SecretRedactionConfig, after: &SecretRedactionConfig) -> bool {
    fn mode_rank(mode: &str) -> u8 {
        match mode {
            "block" => 3,
            "placeholder" => 2,
            "vault" => 1,
            _ => 0,
        }
    }
    fn effective(cfg: &SecretRedactionConfig, key: &str) -> (bool, u8) {
        let mut enabled = cfg.enabled;
        let mut mode = cfg.mode.as_str();
        if let Some(over) = cfg.overrides.get(key) {
            if let Some(e) = over.enabled {
                enabled = e;
            }
            if let Some(m) = &over.mode {
                mode = m.as_str();
            }
        }
        (enabled, if enabled { mode_rank(mode) } else { 0 })
    }
    if before.enabled && !after.enabled {
        return true;
    }
    if before.enabled && after.enabled && mode_rank(&after.mode) < mode_rank(&before.mode) {
        return true;
    }
    let cats = |c: &Categories| [c.provider_keys, c.generic, c.passwords, c.pii];
    if cats(&before.categories)
        .iter()
        .zip(cats(&after.categories).iter())
        .any(|(b, a)| *b && !*a)
    {
        return true;
    }
    let keys: std::collections::BTreeSet<&String> = before
        .overrides
        .keys()
        .chain(after.overrides.keys())
        .collect();
    if keys.iter().any(|key| {
        let (b_enabled, b_rank) = effective(before, key);
        let (a_enabled, a_rank) = effective(after, key);
        (b_enabled && !a_enabled) || a_rank < b_rank
    }) {
        return true;
    }
    if !before.restore_tool_args && after.restore_tool_args {
        return true;
    }
    if before.label_style == "generic" && after.label_style == "masked" {
        return true;
    }
    if after.vault_ttl_hours > before.vault_ttl_hours {
        return true;
    }
    // Storage: lossy keeps nothing restorable (tightest), encrypted
    // persists sealed, ram persists restorable in memory only.
    fn storage_rank(storage: &str) -> u8 {
        match storage {
            "lossy" => 2,
            "encrypted" => 1,
            _ => 0,
        }
    }
    storage_rank(&after.storage) < storage_rank(&before.storage)
}


impl SecretRedactionStore {
    /// Merge a PUT patch onto the current document, refuse an
    /// admin-key downgrade, and persist — all under the config
    /// write lock, so the checked document is the replaced one.
    /// The restore writer gate is taken first (Eli BLOCK7):
    /// this is the production config writer, and ungated it
    /// merged onto the pre-restore document and persisted it
    /// over the restored one (the gated `replace` is test-only
    /// in practice). Merge, downgrade check, vault check, and
    /// persist all describe the restored document.
    #[allow(clippy::result_large_err)]
    pub fn replace_merged_checked(
        &self,
        patch: &Map<String, Value>,
        admin_credential: bool,
    ) -> Result<SecretRedactionConfig, ApiError> {
        let _writer_gate = crate::server::backup::restore_writer_gate();
        let mut guard = self.config.write().unwrap_or_else(|e| e.into_inner());
        let current = guard.clone();
        let mut incoming = merge_put(&current, patch)?;
        if admin_credential && redaction_downgrade(&current, &incoming) {
            return Err(ApiError::new(
                403,
                "weakening secret redaction requires an operator session or the master key",
            ));
        }
        validate(&incoming)?;
        incoming.restore_tool_args_migrated = true;
        if incoming.storage == "encrypted" && current.storage != "encrypted" {
            let vault = self.vault.lock().unwrap_or_else(|e| e.into_inner());
            if !vault.is_unlocked() {
                return Err(ApiError::new(
                    422,
                    vault.error.clone().unwrap_or_else(|| {
                        "storage \"encrypted\" needs an unlocked vault: enter the vault passphrase in settings, or set a vault key in the gateway process environment and restart; the key is never stored beside the vault".into()
                    }),
                ));
            }
        }
        incoming.counters = guard.counters.clone();
        self.persist(&incoming)?;
        *guard = incoming.clone();
        Ok(incoming)
    }
}

/// Run a vault/config writer with the credential proof
/// rechecked inside the writer gate (Eli BLOCK7 session proof;
/// BLOCK8 every proof kind). The proof is captured before the
/// handler's authorization check; if a restore or a
/// password-change/force-lock composite landed while this
/// request waited on the gate, the proof is stale and the
/// writer never runs — a stale session cannot re-unlock or
/// rekey the vault after the force-lock, a revoked admin key
/// cannot write config, and a closed open-dev default cannot
/// downgrade redaction. `None` is the stale-proof refusal.
fn writer_with_proof<T>(
    state: &Arc<AppState>,
    proof: Option<crate::server::auth::CredentialProof>,
    apply: impl FnOnce() -> T,
) -> Option<T> {
    let _writer_gate = proof
        .as_ref()
        .and_then(|proof| proof.acquire_writer_gate(state))?;
    Some(apply())
}

/// `PUT /v1/security/secret-redaction` — full replace of the editable
/// fields (counters are server-owned and preserved).
#[allow(clippy::result_large_err)]
pub async fn put_config(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Response {
    // Management proof: session, master, admin key, or the
    // open-dev default — every kind rechecked inside the gate
    // (Eli BLOCK8), not just the session kind.
    let proof = crate::server::auth::capture_management_proof(&state, &headers);
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let patch: Map<String, Value> = match serde_json::from_slice(&bytes) {
        Ok(c) => c,
        Err(e) => return ApiError::new(400, format!("invalid JSON body: {e}")).into(),
    };
    if patch.contains_key("passphrase") || patch.contains_key("vault_passphrase") {
        return ApiError::new(
            400,
            "the vault passphrase is not a config field; POST it to /v1/security/secret-redaction/vault/unlock",
        )
        .into();
    }
    // Merge, downgrade-check and write under one store lock:
    // separate get-then-replace let a stale admin no-op land
    // after an operator tightening and silently undo it.
    // Proof rechecked inside the writer gate (Eli BLOCK8): a
    // session evicted by a restore/password change, an admin
    // key revoked by the password-change composite, or an
    // open-dev default closed while this PUT waited must not
    // write — and a revoked admin key must not fall through to
    // the master/open-dev downgrade allowance. The admin
    // classification comes from the captured proof kind; the
    // closure only runs after that proof rechecks current.
    let admin_credential = proof.as_ref().is_some_and(|proof| proof.is_admin());
    let applied = writer_with_proof(&state, proof, || {
        state
            .secret_redaction
            .replace_merged_checked(&patch, admin_credential)
    });
    let applied = match applied {
        Some(result) => result,
        None => Err(ApiError::new(
            401,
            "session is no longer current; log in again and retry",
        )),
    };
    match applied {
        Ok(saved) => {
            state.audit(
                "security.secret_redaction",
                format!(
                    "enabled={} mode={} storage={} label_style={}",
                    saved.enabled, saved.mode, saved.storage, saved.label_style
                ),
                true,
            );
            (axum::http::StatusCode::OK, axum::Json(state.secret_redaction.document()),).into_response()
        }
        Err(e) => e.into(),
    }
}

/// `POST /v1/security/secret-redaction/vault/unlock` — create or
/// unlock the encrypted vault with the passphrase entered in settings.
/// Operator session only: an admin API key must not set or guess the
/// vault passphrase. The passphrase is never stored or logged.
#[allow(clippy::result_large_err)]
pub async fn unlock_vault(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Response {
    let proof = crate::server::auth::capture_operator_proof(&state, &headers);
    if let Err(e) = crate::server::auth::require_operator(&state, &headers, "vault passphrase") {
        return e.into();
    }
    #[derive(Deserialize)]
    struct UnlockBody {
        passphrase: String,
    }
    let mut body: UnlockBody = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(_) => {
            return ApiError::new(400, "body must be {\"passphrase\": \"…\"}").into();
        }
    };
    // Admission before the gate: writer_with_proof blocks on
    // the writer-gate mutex, so acquiring the KDF slot only
    // inside the store let excess requests queue there
    // unbounded, blocking runtime workers, and never reach the
    // single-flight check. Acquire after auth + body parse (an
    // unauthenticated or malformed request must not consume
    // the slot), hold across the gate wait, and refuse excess
    // with 429 at once. Saturation is not a verdict: no failed
    // guess is recorded for a passphrase never checked. The
    // proof is still rechecked inside the gate, unchanged.
    let applied = match state.secret_redaction.try_begin_vault_kdf() {
        Some(kdf) => writer_with_proof(&state, proof, || {
            state
                .secret_redaction
                .unlock_vault_admitted(body.passphrase, kdf)
        }),
        None => {
            unsafe { body.passphrase.as_bytes_mut().fill(0) };
            Some(Err(ApiError::new(
                429,
                "a vault passphrase check is already running; try again shortly",
            )))
        }
    };
    let applied = match applied {
        Some(result) => result,
        None => Err(ApiError::new(
            401,
            "session is no longer current; log in again and retry",
        )),
    };
    match applied {
        Ok(()) => {
            state.audit("security.secret_redaction_vault_unlock", "unlocked", true);
            (axum::http::StatusCode::OK, axum::Json(state.secret_redaction.document()),)
                .into_response()
        }
        Err(e) => {
            state.audit(
                "security.secret_redaction_vault_unlock",
                format!("refused status={}", e.status),
                false,
            );
            e.into()
        }
    }
}

/// `POST /v1/security/secret-redaction/vault/lock` — lock a
/// settings-unlocked vault, wiping the in-memory key.
#[allow(clippy::result_large_err)]
pub async fn lock_vault(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let proof = crate::server::auth::capture_operator_proof(&state, &headers);
    if let Err(e) = crate::server::auth::require_operator(&state, &headers, "vault passphrase") {
        return e.into();
    }
    let applied = writer_with_proof(&state, proof, || {
        state.secret_redaction.lock_vault()
    });
    let applied = match applied {
        Some(result) => result,
        None => Err(ApiError::new(
            401,
            "session is no longer current; log in again and retry",
        )),
    };
    match applied {
        Ok(()) => {
            state.audit("security.secret_redaction_vault_lock", "locked", true);
            (axum::http::StatusCode::OK, axum::Json(state.secret_redaction.document()),)
                .into_response()
        }
        Err(e) => e.into(),
    }
}

/// `POST /v1/security/secret-redaction/vault/rekey` — rotate passphrase.
#[allow(clippy::result_large_err)]
pub async fn rekey_vault(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Response {
    let proof = crate::server::auth::capture_operator_proof(&state, &headers);
    if let Err(e) = crate::server::auth::require_operator(&state, &headers, "vault passphrase") {
        return e.into();
    }
    #[derive(Deserialize)]
    struct RekeyBody {
        current_passphrase: String,
        new_passphrase: String,
    }
    let mut body: RekeyBody = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(_) => {
            return ApiError::new(
                400,
                "body must be {\"current_passphrase\": \"…\", \"new_passphrase\": \"…\"}",
            )
            .into();
        }
    };
    // Admission before the blocking writer gate, exactly as
    // unlock: excess rekeys 429 at once instead of queueing on
    // the gate mutex, and saturation records no failed guess.
    let applied = match state.secret_redaction.try_begin_vault_kdf() {
        Some(kdf) => writer_with_proof(&state, proof, || {
            state.secret_redaction.rekey_vault_admitted(
                body.current_passphrase,
                body.new_passphrase,
                kdf,
            )
        }),
        None => {
            unsafe {
                body.current_passphrase.as_bytes_mut().fill(0);
                body.new_passphrase.as_bytes_mut().fill(0);
            }
            Some(Err(ApiError::new(
                429,
                "a vault passphrase check is already running; try again shortly",
            )))
        }
    };
    let applied = match applied {
        Some(result) => result,
        None => Err(ApiError::new(
            401,
            "session is no longer current; log in again and retry",
        )),
    };
    match applied {
        Ok(()) => {
            state.audit("security.secret_redaction_vault_rekey", "passphrase rotated", true,);
            (axum::http::StatusCode::OK, axum::Json(state.secret_redaction.document()),)
                .into_response()
        }
        Err(e) => {
            state.audit(
                "security.secret_redaction_vault_rekey",
                format!("refused status={}", e.status),
                false,
            );
            e.into()
        }
    }
}

/// Merge a PUT body onto the current config (see `put_config`).
/// A wrong-typed field is a 400 with no state change — never a silent
/// reset to disabled defaults, which would turn redaction off on a typo.
pub fn merge_put(
    current: &SecretRedactionConfig,
    patch: &Map<String, Value>,
) -> Result<SecretRedactionConfig, ApiError> {
    // Unknown keys are caller errors, not silent no-ops: a typo'd
    // field must not report a successful save. The server-owned
    // `vault` status and `counters` from a GET round-trip are the
    // only tolerated extras, and both are ignored on write.
    const KNOWN: [&str; 11] = [
        "enabled",
        "mode",
        "storage",
        "vault_ttl_hours",
        "label_style",
        "categories",
        "restore_tool_args",
        "restore_tool_args_migrated",
        "counters",
        "overrides",
        "vault",
    ];
    for key in patch.keys() {
        if !KNOWN.contains(&key.as_str()) {
            return Err(ApiError::new(
                400,
                format!("unknown secret-redaction field {key:?}"),
            ));
        }
    }
    let mut base = serde_json::to_value(current).unwrap_or_else(|_| json!({}));
    if let Value::Object(object) = &mut base {
        for (key, value) in patch {
            if key == "vault" || key == "counters" {
                continue;
            }
            if key == "categories" {
                // Merge per category: a partial categories object
                // must not reset the unmentioned categories to
                // factory defaults.
                if let (Some(current_cats), Some(patch_cats)) = (
                    object.get_mut("categories").and_then(|v| v.as_object_mut()),
                    value.as_object(),
                ) {
                    for (cat, cat_value) in patch_cats {
                        if !["provider_keys", "generic", "passwords", "pii"]
                            .contains(&cat.as_str())
                        {
                            return Err(ApiError::new(
                                400,
                                format!("unknown secret-redaction category {cat:?}"),
                            ));
                        }
                        current_cats.insert(cat.clone(), cat_value.clone());
                    }
                    continue;
                }
            }
            object.insert(key.clone(), value.clone());
        }
    }
    serde_json::from_value(base)
        .map_err(|e| ApiError::new(400, format!("invalid secret-redaction config: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> SecretRedactionConfig {
        SecretRedactionConfig {
            enabled: true,
            ..Default::default()
        }
    }

    fn mask(body: &mut Value, cfg: &SecretRedactionConfig) -> Vault {
        let taken = existing_labels(body);
        let mut vault = Vault::default();
        mask_value(body, cfg, &mut vault, &taken);
        if !vault.entries.is_empty() {
            exact_mask_value(body, &mut vault);
        }
        vault
    }

    #[test]
    fn provider_keys_are_masked_and_restored() {
        let mut body = json!({
            "model": "openai/gpt-x",
            "messages": [{ "role": "user", "content":
                "my key is sk-proj-abcdefghijklmnopqrstuvwxyz0123456789 and anthropic sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789" }]
        });
        let vault = mask(&mut body, &cfg());
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert!(!text.contains("sk-proj-"), "{text}");
        assert!(!text.contains("sk-ant-"), "{text}");
        assert!(text.contains("[SECRET:openai:"), "{text}");
        assert!(text.contains("[SECRET:anthropic:"), "{text}");
        assert_eq!(vault.count(), 2);
        let restored = vault.restore_text(text);
        assert!(restored.contains("sk-proj-abcdefghijklmnopqrstuvwxyz0123456789"));
    }

    #[test]
    fn same_secret_gets_one_label_and_existing_labels_are_not_reused() {
        let mut body = json!({
            "messages": [{ "role": "user", "content":
                "literal [SECRET:openai:1] then ghp_abcdefghijklmnopqrstuvwxyz0123456789ABCD twice ghp_abcdefghijklmnopqrstuvwxyz0123456789ABCD" }]
        });
        let vault = mask(&mut body, &cfg());
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert_eq!(vault.count(), 1);
        assert_eq!(text.matches("[SECRET:github:").count(), 2, "{text}");
        // Restore must not rewrite the user's literal label.
        let restored = vault.restore_text(text);
        assert!(restored.contains("literal [SECRET:openai:1]"), "{restored}");
    }

    #[test]
    fn assignments_passwords_and_userinfo_are_masked() {
        let mut body = json!({
            "messages": [{ "role": "user", "content":
                "api_key = \"tok-router-9f8e7d6c5b4a3210\" password: hunter2hunter2 clone https://alice:s3cr3tpass@example.com/repo.git" }]
        });
        let vault = mask(&mut body, &cfg());
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert!(!text.contains("tok-router-9f8e"), "{text}");
        assert!(!text.contains("hunter2hunter2"), "{text}");
        assert!(!text.contains("s3cr3tpass"), "{text}");
        assert!(text.contains("alice:"), "username stays: {text}");
        assert_eq!(vault.count(), 3);
    }

    #[test]
    fn session_tokens_are_masked_by_shape() {
        let mut body = json!({
            "messages": [{ "role": "user", "content":
                "dashboard sess_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef lane ses_0123456789abABCDEFGHIJKLMN" }]
        });
        let vault = mask(&mut body, &cfg());
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert!(!text.contains("sess_0123"), "{text}");
        assert!(!text.contains("ses_0123"), "{text}");
        assert_eq!(vault.count(), 2);
    }

    #[test]
    fn sse_boundary_handles_crlf_and_exact_mask_bytes() {
        assert_eq!(sse_event_boundary("data: x\r\n\r\ndata: y"), Some(11));
        assert_eq!(sse_event_boundary("data: x\n\ndata: y"), Some(9));
        assert_eq!(sse_event_boundary("data: x\r\n"), None);
        let mut vault = Vault::default();
        vault.entries.push(("[SECRET:proxy:1]".into(), "canary-secret-123".into()));
        let masked = exact_mask_bytes(b"\x00\x01canary-secret-123\xff", &vault);
        assert_eq!(masked, b"\x00\x01[SECRET:proxy:1]\xff".to_vec());
    }

    #[test]
    fn placeholders_and_clean_text_are_untouched() {
        let mut body = json!({
            "messages": [{ "role": "user", "content":
                "set api_key = \"your-api-key-here\" and password = \"********\" then run the tests" }]
        });
        let vault = mask(&mut body, &cfg());
        assert!(vault.is_empty(), "{:?}", vault.kinds);
    }

    #[test]
    fn context_hint_labels_unknown_secrets() {
        let mut body = json!({
            "messages": [{ "role": "user", "content":
                "my token-router key: api_key=abcd1234efgh5678ijkl" }]
        });
        let vault = mask(&mut body, &cfg());
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert!(text.contains("[SECRET:token-router:"), "{text}");
        assert_eq!(vault.kinds, vec!["token-router".to_string()]);
    }

    #[test]
    fn masked_style_keeps_prefix_and_suffix_but_not_passwords() {
        let mut c = cfg();
        c.label_style = "masked".into();
        let mut body = json!({
            "messages": [{ "role": "user", "content":
                "cfat_abcdefghijklmnopqrstuvwxyz0123 password: hunter2hunter2" }]
        });
        let vault = mask(&mut body, &c);
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert!(
            text.contains("[SECRET:cfat_abc…0123]"),
            "masked shape is the whole label, no numbering: {text}"
        );
        assert!(!text.contains("[SECRET:1:"), "{text}");
        assert!(!text.contains("abcdefghijklmnopqrstuvwxyz"), "{text}");
        assert!(text.contains("[SECRET:password:"), "passwords generic: {text}");
        assert_eq!(vault.count(), 2);
    }

    #[test]
    fn masked_labels_number_only_on_shape_collision() {
        let mut c = cfg();
        c.label_style = "masked".into();
        // Two different secrets with the same visible head and tail mask
        // to the same shape; only the second needs a disambiguator, and
        // each label must still restore its own secret.
        let first = "sk-proj-aaaaaaaaaaaaaaaaaaaaaaaa1234";
        let second = "sk-proj-bbbbbbbbbbbbbbbbbbbbbbbb1234";
        let mut body = json!({
            "messages": [{ "role": "user", "content": format!("{first} and {second}") }]
        });
        let vault = mask(&mut body, &c);
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert!(text.contains("[SECRET:sk-pro…1234]"), "{text}");
        assert!(text.contains("[SECRET:sk-pro…1234:2]"), "{text}");
        assert_eq!(vault.count(), 2);
        assert_eq!(
            vault.restore_text("[SECRET:sk-pro…1234] / [SECRET:sk-pro…1234:2]"),
            format!("{first} / {second}")
        );

        // Literal label-shaped text in the request also forces the
        // suffix, so restore never rewrites the user's own text.
        let mut body = json!({
            "messages": [{ "role": "user", "content":
                format!("literal [SECRET:sk-pro…1234] then {first}") }]
        });
        let vault = mask(&mut body, &c);
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert!(text.contains("then [SECRET:sk-pro…1234:2]"), "{text}");
        let restored = vault.restore_text(text);
        assert!(restored.contains("literal [SECRET:sk-pro…1234]"), "{restored}");
        assert!(restored.contains(first), "{restored}");
    }

    #[test]
    fn encrypted_masked_labels_put_random_tag_after_shape() {
        let mut vault = Vault {
            random_labels: true,
            ..Default::default()
        };
        let taken = HashSet::new();
        let label = vault.label_for(
            "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789",
            "openai",
            "masked",
            &taken,
        );
        let tag = label
            .strip_prefix("[SECRET:sk-pro…6789:")
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or_else(|| panic!("masked shape first, tag after: {label}"));
        assert_eq!(tag.len(), 12, "{label}");
        assert!(tag.chars().all(|ch| ch.is_ascii_hexdigit()), "{label}");
    }

    #[test]
    fn pii_is_opt_in_and_cards_must_pass_luhn() {
        let mut body = json!({
            "messages": [{ "role": "user", "content":
                "mail me at pedro@example.com card 4242 4242 4242 4242 order 1234 5678 9012 3456" }]
        });
        let vault = mask(&mut body, &cfg());
        assert!(vault.is_empty(), "pii off by default");
        let mut c = cfg();
        c.categories.pii = true;
        let vault = mask(&mut body, &c);
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert!(!text.contains("pedro@example.com"), "{text}");
        assert!(!text.contains("4242 4242"), "{text}");
        assert!(text.contains("1234 5678"), "non-Luhn number stays: {text}");
        assert_eq!(vault.count(), 2);
    }

    #[test]
    fn pem_private_key_block_is_masked_whole() {
        let pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAsecretmaterial\n-----END RSA PRIVATE KEY-----";
        let mut body = json!({
            "messages": [{ "role": "user", "content": format!("here:\n{pem}\nthanks") }]
        });
        let vault = mask(&mut body, &cfg());
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert!(!text.contains("secretmaterial"), "{text}");
        assert!(text.contains("[SECRET:private-key:"), "{text}");
        assert_eq!(vault.count(), 1);
    }

    #[test]
    fn model_note_injected_only_when_detected() {
        let mut clean = json!({ "messages": [{ "role": "user", "content": "hi" }] });
        let vault = mask(&mut clean, &cfg());
        assert!(vault.is_empty());
        assert_eq!(clean["messages"].as_array().unwrap().len(), 1);

        let mut dirty = json!({
            "messages": [
                { "role": "system", "content": "be nice" },
                { "role": "user", "content": "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789" }
            ]
        });
        let vault = mask(&mut dirty, &cfg());
        assert!(!vault.is_empty());
        inject_model_note(&mut dirty, MODEL_NOTE);
        let rows = dirty["messages"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["content"], "be nice", "operator prompt keeps position");
        assert!(rows[1]["content"].as_str().unwrap().contains("secret redaction"));
    }

    #[test]
    fn restore_skips_tool_arguments_when_turned_off() {
        let mut body = json!({
            "messages": [{ "role": "user", "content": "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789" }]
        });
        let vault = mask(&mut body, &cfg());
        let label = vault.entries[0].0.clone();
        let mut response = json!({
            "choices": [{ "message": {
                "content": format!("your key {label} works"),
                "tool_calls": [{ "function": { "name": "write", "arguments": format!("{{\"key\":\"{label}\"}}") } }]
            } }]
        });
        let outcome = MaskOutcome {
            vault,
            restore: true,
            restore_tool_args: false,
            output_cfg: None,
            request_masked: true,
            exact_only: false,
        };
        restore_value(&mut response, &outcome, false);
        let message = &response["choices"][0]["message"];
        assert!(message["content"].as_str().unwrap().contains("sk-proj-"));
        assert!(
            message["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .unwrap()
                .contains(&label),
            "tool args keep the label"
        );
    }

    #[test]
    fn tool_call_restore_is_on_by_default_and_restores_arguments() {
        assert!(SecretRedactionConfig::default().restore_tool_args);
        let mut body = json!({
            "messages": [{ "role": "user", "content": "password: randompass99" }]
        });
        let vault = mask(&mut body, &cfg());
        let label = vault.entries[0].0.clone();
        let mut response = json!({
            "choices": [{ "message": {
                "content": format!("setting it via {label}"),
                "tool_calls": [{ "function": { "name": "run",
                    "arguments": format!("{{\"cmd\":\"set-password {label}\"}}") } }]
            } }]
        });
        let outcome = MaskOutcome {
            vault,
            restore: true,
            restore_tool_args: cfg().restore_tool_args,
            output_cfg: None,
            request_masked: true,
            exact_only: false,
        };
        restore_value(&mut response, &outcome, false);
        let args = response["choices"][0]["message"]["tool_calls"][0]["function"]
            ["arguments"]
            .as_str()
            .unwrap();
        assert!(args.contains("randompass99"), "{args}");
        assert!(!args.contains(&label), "{args}");
    }

    #[test]
    fn saved_pre_default_config_migrates_tool_restore_on_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(FILE_NAME),
            r#"{"enabled":true,"restore_tool_args":false}"#,
        )
        .unwrap();
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        assert!(store.get().restore_tool_args, "old default flips on");
        // An explicit save turning it off is a choice and sticks.
        let mut off = store.get();
        off.restore_tool_args = false;
        off.restore_tool_args_migrated = false;
        store.replace(off).unwrap();
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        assert!(!store.get().restore_tool_args, "explicit off stays off");
    }

    #[test]
    fn seeded_credential_already_in_vault_never_restores() {
        // ERIS1-01: a held credential that was once pasted and
        // minted as a persistent entry must become never-restore
        // when seeding finds it already known, in every spelling:
        // exact, duplicate labels, trimmed, and composite entries
        // containing the credential.
        let key = "sk-proj-gatewaycanary1234567890abcdef";
        let mut vault = Vault {
            entries: vec![
                ("[SECRET:openai:abc123]".into(), key.into()),
                ("[SECRET:openai:def456]".into(), key.into()),
                (
                    "[SECRET:password:aaa111]".into(),
                    format!("  {key}  "),
                ),
                (
                    "[SECRET:password:bbb222]".into(),
                    format!("Bearer {key}"),
                ),
                (
                    "[SECRET:password:ccc333]".into(),
                    "unrelated-user-secret-99".into(),
                ),
            ],
            random_labels: true,
            ..Default::default()
        };
        seed_known_secrets(
            &mut vault,
            vec![(key.to_string(), "gateway".to_string(), 4)],
            &HashSet::new(),
        );
        for label in [
            "[SECRET:openai:abc123]",
            "[SECRET:openai:def456]",
            "[SECRET:password:aaa111]",
            "[SECRET:password:bbb222]",
        ] {
            assert_eq!(vault.restore_text(label), label, "{label} restored");
        }
        assert_eq!(
            vault.restore_text("[SECRET:password:ccc333]"),
            "unrelated-user-secret-99",
            "unrelated entry must still restore"
        );
        // Reuse in the same request must not re-mint the held
        // credential into the persistent vault.
        let label = vault.label_for(key, "openai", "generic", &HashSet::new());
        assert_eq!(label, "[SECRET:openai:abc123]");
        assert!(vault.minted.is_empty(), "held credential re-minted: {:?}", vault.minted);
    }

    #[test]
    fn composite_containing_seeded_credential_never_restores_or_persists() {
        // Same family, minted after seeding: a composite detection
        // wrapping a held credential must not become a restorable
        // or persistent entry.
        let key = "sk-proj-gatewaycanary1234567890abcdef";
        let mut vault = Vault {
            random_labels: true,
            ..Default::default()
        };
        seed_known_secrets(
            &mut vault,
            vec![(key.to_string(), "gateway".to_string(), 4)],
            &HashSet::new(),
        );
        let composite = format!("Bearer {key} extra");
        let label = vault.label_for(&composite, "password", "generic", &HashSet::new());
        assert_eq!(vault.restore_text(&label), label, "composite restored");
        assert!(vault.minted.is_empty(), "composite persisted: {:?}", vault.minted);
    }

    #[test]
    fn short_seeded_substring_does_not_block_unrelated_restore() {
        // Precision guard: a short seeded fragment (a username)
        // appearing inside an unrelated user secret does not make
        // that secret a held credential.
        let mut vault = Vault {
            entries: vec![(
                "[SECRET:password:abc123]".into(),
                "myadminpass99".into(),
            )],
            ..Default::default()
        };
        seed_known_secrets(
            &mut vault,
            vec![("admin".to_string(), "proxy".to_string(), 4)],
            &HashSet::new(),
        );
        assert_eq!(
            vault.restore_text("[SECRET:password:abc123]"),
            "myadminpass99"
        );
    }

    #[test]
    fn invalid_config_fails_closed_at_boot_and_reload() {
        // ERIS1-02 family: every semantic-invalid spelling blocks
        // at boot (never the disabled default) and on reload
        // (never adopted, never keeps a weaker live config).
        for (name, doc) in [
            ("mode", r#"{"enabled":true,"mode":"bogus"}"#),
            ("ttl-zero", r#"{"enabled":true,"vault_ttl_hours":0}"#),
            ("ttl-huge", r#"{"enabled":true,"vault_ttl_hours":100000}"#),
            ("storage", r#"{"enabled":true,"storage":"bogus"}"#),
            ("label-style", r#"{"enabled":true,"label_style":"bogus"}"#),
            (
                "override-mode",
                r#"{"enabled":true,"overrides":{"key_1":{"mode":"bogus"}}}"#,
            ),
            ("disabled-but-invalid", r#"{"enabled":false,"mode":"bogus"}"#),
        ] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join(FILE_NAME), doc).unwrap();
            let store = SecretRedactionStore::with_key_material(dir.path(), None);
            let got = store.get();
            assert!(
                got.enabled && got.mode == "block",
                "{name} boot must fail closed, got {got:?}"
            );
        }
        // Corrupt JSON already blocked; missing file is a fresh
        // install and stays the disabled default; valid config is
        // preserved verbatim.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE_NAME), "{not json").unwrap();
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        assert!(store.get().enabled && store.get().mode == "block", "corrupt boot");
        let dir = tempfile::tempdir().unwrap();
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        assert!(!store.get().enabled, "missing file is fresh-install default");
        std::fs::write(
            dir.path().join(FILE_NAME),
            r#"{"enabled":true,"mode":"placeholder","restore_tool_args_migrated":true}"#,
        )
        .unwrap();
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        assert_eq!(store.get().mode, "placeholder", "valid boot preserved");

        // Reload: invalid and corrupt documents fail closed, a
        // valid document is adopted with the boot migration, and
        // a missing document is the fresh-install default.
        let dir = tempfile::tempdir().unwrap();
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        store.replace(cfg()).unwrap();
        for (name, doc) in [
            ("ttl-zero", r#"{"enabled":true,"vault_ttl_hours":0}"#),
            ("mode", r#"{"enabled":true,"mode":"bogus"}"#),
            ("corrupt", "{not json"),
        ] {
            std::fs::write(dir.path().join(FILE_NAME), doc).unwrap();
            store.reload();
            let got = store.get();
            assert!(
                got.enabled && got.mode == "block",
                "{name} reload must fail closed, got {got:?}"
            );
        }
        std::fs::write(
            dir.path().join(FILE_NAME),
            r#"{"enabled":true,"mode":"placeholder","restore_tool_args":false}"#,
        )
        .unwrap();
        store.reload();
        assert_eq!(store.get().mode, "placeholder", "valid reload adopted");
        assert!(
            store.get().restore_tool_args,
            "reload applies the same tool-restore migration as boot"
        );
        std::fs::remove_file(dir.path().join(FILE_NAME)).unwrap();
        store.reload();
        assert!(!store.get().enabled, "missing reload is fresh-install default");
    }

    #[test]
    fn unusable_config_write_blocks_persist_until_valid_reload() {
        // A corrupt, non-object, or semantically invalid document
        // found on reload is neither quarantined nor adopted; it
        // stays on disk, so a later panel save or detection
        // counter persist must refuse instead of silently
        // overwriting it (the unknown-field guard reports nothing
        // for non-object shapes). A valid reload clears the block.
        for (name, doc) in [
            ("corrupt", "{not json"),
            ("non-object", "[]"),
            ("positional", r#"[true,"block"]"#),
            ("null", "null"),
            ("string", r#""block""#),
            ("number", "42"),
            ("bool", "true"),
            ("invalid", r#"{"enabled":true,"mode":"bogus"}"#),
        ] {
            assert!(
                validate_config_document(doc).is_err(),
                "{name}: restore validation must refuse"
            );
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(FILE_NAME);
            let store = SecretRedactionStore::with_key_material(dir.path(), None);
            store.replace(cfg()).unwrap();
            std::fs::write(&path, doc).unwrap();
            store.reload();
            assert!(
                store.get().enabled && store.get().mode == "block",
                "{name} reload must fail closed"
            );
            assert!(
                store.replace(cfg()).is_err(),
                "{name}: save must refuse while write-blocked"
            );
            store.record_detections(&["openai".into()]);
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                doc,
                "{name}: original document untouched"
            );
            std::fs::write(
                &path,
                r#"{"enabled":true,"mode":"placeholder","restore_tool_args_migrated":true}"#,
            )
            .unwrap();
            store.reload();
            store
                .replace(cfg())
                .unwrap_or_else(|e| panic!("{name}: valid reload unblocks: {e}"));
        }
        // Boot siblings: a semantically invalid document and an
        // unreadable one (path is a directory) write-block too;
        // the boot verdict must not be discarded.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let doc = r#"{"enabled":true,"mode":"bogus"}"#;
        std::fs::write(&path, doc).unwrap();
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        assert!(store.replace(cfg()).is_err(), "invalid boot write-blocks");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), doc);
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(FILE_NAME)).unwrap();
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        assert!(store.get().enabled && store.get().mode == "block");
        assert!(store.replace(cfg()).is_err(), "unreadable boot write-blocks");
        assert!(dir.path().join(FILE_NAME).is_dir(), "original untouched");
        // Non-object boot: `[]` is not a fresh install; it fails
        // closed, write-blocks, and stays byte-identical.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, "[]").unwrap();
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        assert!(store.get().enabled && store.get().mode == "block");
        assert!(store.replace(cfg()).is_err(), "non-object boot write-blocks");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[]");
    }

    #[test]
    fn known_secret_echoed_bare_in_tool_result_is_remasked() {
        // Seeded from the encrypted vault: no credential context around
        // the bare value in the tool result, shape detection would miss
        // it, exact match must not.
        let mut vault = Vault {
            entries: vec![("[SECRET:password:abc123]".into(), "randompass99".into())],
            ..Default::default()
        };
        let mut body = json!({
            "messages": [
                { "role": "tool", "content": "password set to randompass99 ok" },
                { "role": "user", "content": "thanks" }
            ]
        });
        let taken = existing_labels(&body);
        mask_value(&mut body, &cfg(), &mut vault, &taken);
        exact_mask_value(&mut body, &mut vault);
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert!(!text.contains("randompass99"), "{text}");
        assert!(text.contains("[SECRET:password:abc123]"), "{text}");
        assert_eq!(vault.kinds, vec!["password".to_string()]);
    }

    #[test]
    fn bare_echo_before_the_detecting_field_is_remasked() {
        // RAM storage, next request: the tool result (bare echo) sits
        // ahead of the original message that detection can see.
        let mut body = json!({
            "messages": [
                { "role": "tool", "content": "done: randompass99" },
                { "role": "user", "content": "set my password to randompass99 please" }
            ]
        });
        let vault = mask(&mut body, &cfg());
        let tool = body["messages"][0]["content"].as_str().unwrap();
        let user = body["messages"][1]["content"].as_str().unwrap();
        assert!(!tool.contains("randompass99"), "{tool}");
        assert!(!user.contains("randompass99"), "{user}");
        assert_eq!(vault.count(), 1);
    }

    #[test]
    fn model_note_matches_restore_behaviour() {
        let mut c = cfg();
        assert!(model_note(&c, "vault").contains("tool call arguments"));
        c.restore_tool_args = false;
        assert!(!model_note(&c, "vault").contains("tool call arguments"));
        c.restore_tool_args = true;
        c.storage = "lossy".into();
        assert!(model_note(&c, "vault").contains("not restored"));
        c.storage = "ram".into();
        assert!(model_note(&c, "placeholder").contains("not restored"));
    }

    #[test]
    fn model_note_never_corrupts_embeddings_input() {
        for input in [
            json!(["embed sk-proj-abcdefghijklmnopqrstuvwxyz0123456789"]),
            json!([[1, 2, 3], [4, 5]]),
            json!(["a", { "role": "user", "content": "b" }]),
        ] {
            let mut body = json!({ "model": "m", "input": input });
            let before = body.clone();
            inject_model_note(&mut body, MODEL_NOTE);
            assert_eq!(body, before, "non-chat input array must be untouched");
        }
        // Responses-shaped input items do get the note.
        let mut body = json!({
            "input": [{ "role": "user", "content": "hi" }]
        });
        inject_model_note(&mut body, MODEL_NOTE);
        let rows = body["input"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["role"], "system");
        // A `system` array of strings is not Anthropic blocks.
        let mut body = json!({ "system": ["a", "b"], "messages": [] });
        inject_model_note(&mut body, MODEL_NOTE);
        assert_eq!(body["system"], json!(["a", "b"]));
    }

    #[test]
    fn merge_put_rejects_wrong_typed_fields() {
        let mut current = cfg();
        current.mode = "block".into();
        for patch in [
            json!({ "enabled": "yes" }),
            json!({ "categories": { "pii": "yes" } }),
            json!({ "overrides": { "key_1": { "enabled": 1 } } }),
            json!({ "restore_tool_args": null }),
        ] {
            let patch = patch.as_object().unwrap().clone();
            let err = merge_put(&current, &patch).unwrap_err();
            assert_eq!(err.status, 400, "{patch:?}");
        }
        // A valid partial patch preserves untouched fields.
        let patch = json!({ "mode": "placeholder" }).as_object().unwrap().clone();
        let merged = merge_put(&current, &patch).unwrap();
        assert!(merged.enabled);
        assert_eq!(merged.mode, "placeholder");
    }

    #[test]
    fn merge_put_rejects_unknown_keys_and_merges_partial_categories() {
        let mut current = cfg();
        current.categories.provider_keys = false;
        current.categories.pii = false;
        // A typo'd key is a 400, not a successful no-op save.
        let patch = json!({ "enabeld": true }).as_object().unwrap().clone();
        assert_eq!(merge_put(&current, &patch).unwrap_err().status, 400);
        let patch = json!({ "categories": { "emails": true } })
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(merge_put(&current, &patch).unwrap_err().status, 400);
        // Partial categories merge onto the current values instead
        // of resetting the unmentioned ones to factory defaults.
        let patch = json!({ "categories": { "pii": true } })
            .as_object()
            .unwrap()
            .clone();
        let merged = merge_put(&current, &patch).unwrap();
        assert!(merged.categories.pii);
        assert!(
            !merged.categories.provider_keys,
            "unmentioned category must keep its current value"
        );
        // GET round-trip extras stay tolerated and ignored.
        let patch = json!({ "vault": {"locked": true}, "counters": {"x": 9} })
            .as_object()
            .unwrap()
            .clone();
        assert!(merge_put(&current, &patch).is_ok());
    }

    fn encrypted_cfg() -> SecretRedactionConfig {
        let mut c = cfg();
        c.storage = "encrypted".into();
        c
    }

    fn passphrase_store(dir: &std::path::Path, pass: &str) -> SecretRedactionStore {
        SecretRedactionStore::with_key_material(
            dir,
            Some(KeyMaterial::Passphrase(pass.into()))
        )
    }

    /// One encrypted-mode request against a store, mirroring mask_request:
    /// seed from the persistent snapshot, mask, seal minted entries.
    fn encrypted_request(
        store: &SecretRedactionStore,
        owner: &str,
        text: &str
    ) -> (String, Vault) {
        // The writer gate is process-global; parallel tests
        // holding it would defer this vault seal. Owning the
        // gate for the helper makes the seal deterministic
        // (held-by-other semantics let the owner proceed).
        let _gate = crate::server::backup::restore_writer_gate();
        let cfg = encrypted_cfg();
        let mut vault = Vault {
            random_labels: true,
            ..Default::default()
        };
        let unlocked = {
            let mut persistent = store.vault.lock().unwrap();
            match persistent.snapshot(owner, now_secs()) {
                Some(entries) => {
                    vault.entries = entries;
                    true
                }
                None => false,
            }
        };
        let mut body = json!({ "messages": [{ "role": "user", "content": text }] });
        let taken = existing_labels(&body);
        mask_value(&mut body, &cfg, &mut vault, &taken);
        if unlocked && !vault.minted.is_empty() {
            let mut persistent = store.vault.lock().unwrap();
            persistent
                .upsert(owner, &vault.minted, cfg.vault_ttl_hours, now_secs())
                .unwrap();
        }
        (
            body["messages"][0]["content"].as_str().unwrap().to_string(),
            vault,
        )
    }

    #[test]
    fn encrypted_storage_requires_a_configured_unlocked_key() {
        let dir = tempfile::tempdir().unwrap();
        let no_key = SecretRedactionStore::with_key_material(dir.path(), None);
        let err = no_key.replace(encrypted_cfg()).unwrap_err();
        assert_eq!(err.status, 422);
        assert!(err.message.contains("passphrase in settings"), "{}", err.message);
        assert_eq!(no_key.get().storage, "ram", "refused PUT changes nothing");
        let doc = no_key.document();
        assert_eq!(doc["vault"]["configured"], false);
        assert_eq!(doc["vault"]["locked"], true);
        assert_eq!(doc["vault"]["entries"], Value::Null);

        let with_key = passphrase_store(dir.path(), "correct horse battery staple");
        with_key.replace(encrypted_cfg()).unwrap();
        let doc = with_key.document();
        assert_eq!(doc["vault"]["configured"], true);
        assert_eq!(doc["vault"]["key_source"], "passphrase");
        assert_eq!(doc["vault"]["locked"], false);
        assert_eq!(doc["vault"]["entries"], 0);
    }

    #[test]
    fn encrypted_vault_restores_across_requests_and_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let secret = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789";
        let store = passphrase_store(dir.path(), "hunter2-but-longer");
        store.replace(encrypted_cfg()).unwrap();
        let (masked, _) = encrypted_request(&store, "key_1", &format!("use {secret} please"));
        assert!(!masked.contains(secret), "{masked}");
        let label = masked
            .split_whitespace()
            .find(|w| w.starts_with("[SECRET:"))
            .unwrap()
            .to_string();
        assert!(label.starts_with("[SECRET:openai:"), "{label}");

        // A later request (fresh store = gateway restart) that only
        // carries the label restores it in the answer.
        let restarted = passphrase_store(dir.path(), "hunter2-but-longer");
        let (_, vault) = encrypted_request(&restarted, "key_1", "what was that key?");
        assert_eq!(vault.restore_text(&format!("it was {label}")), format!("it was {secret}"));
        // The same secret re-masked reuses its label instead of minting.
        let (remasked, _) = encrypted_request(&restarted, "key_1", &format!("again {secret}"));
        assert!(remasked.contains(&label), "{remasked}");
        // Another API-key owner sees nothing of key_1's entries.
        let (_, other) = encrypted_request(&restarted, "key_2", "what was that key?");
        assert_eq!(other.restore_text(&label), label);
    }

    #[test]
    fn wrong_key_locks_vault_and_never_overwrites_it() {
        let dir = tempfile::tempdir().unwrap();
        let secret = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789";
        let store = passphrase_store(dir.path(), "right passphrase");
        store.replace(encrypted_cfg()).unwrap();
        let (masked, _) = encrypted_request(&store, "", &format!("use {secret}"));
        let vault_path = dir.path().join(VAULT_FILE_NAME);
        let sealed_before = std::fs::read(&vault_path).unwrap();

        let wrong = passphrase_store(dir.path(), "wrong passphrase");
        let doc = wrong.document();
        assert_eq!(doc["vault"]["locked"], true);
        assert_eq!(doc["vault"]["entries"], Value::Null);
        assert!(
            doc["vault"]["error"].as_str().unwrap().contains("unrecoverable"),
            "{doc}"
        );
        // Encrypted is already the saved storage, so keeping it while
        // locked saves (unrelated edits must not be gated on unlock);
        // switching away and back into encrypted under the wrong key
        // is refused. Either way the undecryptable file is untouched.
        wrong.replace(encrypted_cfg()).unwrap();
        let mut ram = encrypted_cfg();
        ram.storage = "ram".into();
        wrong.replace(ram).unwrap();
        assert_eq!(wrong.replace(encrypted_cfg()).unwrap_err().status, 422);
        let (_, vault) = encrypted_request(&wrong, "", &format!("use {secret} again"));
        assert_eq!(std::fs::read(&vault_path).unwrap(), sealed_before);
        // Masking still happened (fail closed outbound); the label from
        // the locked request is not the stored one and cannot restore
        // the earlier entry cross-request.
        assert!(!vault.entries.is_empty());
        assert_ne!(vault.entries[0].0, masked.split_whitespace().nth(1).unwrap());
    }

    #[test]
    fn tampered_vault_file_is_detected_and_locked() {
        let dir = tempfile::tempdir().unwrap();
        let store = passphrase_store(dir.path(), "passphrase");
        store.replace(encrypted_cfg()).unwrap();
        encrypted_request(&store, "", "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789");
        let vault_path = dir.path().join(VAULT_FILE_NAME);
        let mut file: VaultFile =
            serde_json::from_str(&std::fs::read_to_string(&vault_path).unwrap()).unwrap();
        let mut ct = unb64(&file.ciphertext).unwrap();
        ct[0] ^= 0xff;
        file.ciphertext = b64(&ct);
        std::fs::write(&vault_path, serde_json::to_string(&file).unwrap()).unwrap();
        let reopened = passphrase_store(dir.path(), "passphrase");
        assert_eq!(reopened.document()["vault"]["locked"], true);
    }

    #[test]
    fn vault_file_holds_no_plaintext_and_is_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let secret = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789";
        let store = passphrase_store(dir.path(), "passphrase");
        store.replace(encrypted_cfg()).unwrap();
        let (masked, _) = encrypted_request(&store, "", &format!("use {secret}"));
        let label = masked.split_whitespace().nth(1).unwrap();
        let on_disk = std::fs::read_to_string(dir.path().join(VAULT_FILE_NAME)).unwrap();
        assert!(!on_disk.contains(secret), "secret must not be on disk");
        assert!(!on_disk.contains(label), "label must not be on disk");
        assert!(!on_disk.contains("passphrase"), "key must not be on disk");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(VAULT_FILE_NAME))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn vault_entries_expire_and_are_bounded() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        let _gate = crate::server::backup::restore_writer_gate();
        let dir = tempfile::tempdir().unwrap();
        let mut vault = PersistentVault::open(
            dir.path(),
            Some(KeyMaterial::Passphrase("passphrase".into())),
        );
        let now = 1_700_000_000;
        vault
            .upsert(
                "",
                &[("[SECRET:openai:aa]".into(), "s3cr3t".into(), "openai".into(),)],
                1,
                now,
            )
            .unwrap();
        assert_eq!(vault.snapshot("", now + 3599).unwrap().len(), 1);
        assert!(vault.snapshot("", now + 3601).unwrap().is_empty(), "TTL expiry");

        let minted: Vec<(String, String, String)> = (0..VAULT_MAX_ENTRIES + 10)
            .map(|i| { (format!("[SECRET:openai:{i}]"), format!("secret-{i}"), "openai".into(),)
            })
            .collect();
        vault.upsert("", &minted, 24, now).unwrap();
        assert_eq!(vault.snapshot("", now).unwrap().len(), VAULT_MAX_ENTRIES);
    }

    #[test]
    fn raw_key_env_forms_and_mismatch_errors() {
        let dir = tempfile::tempdir().unwrap();
        let key_b64 = b64(&[7u8; 32]);
        let store = SecretRedactionStore::with_key_material(
            dir.path(),
            Some(KeyMaterial::RawKey(key_b64))
        );
        store.replace(encrypted_cfg()).unwrap();
        encrypted_request(&store, "", "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789");
        assert_eq!(store.document()["vault"]["key_source"], "key");

        // Same key as hex opens it; a passphrase cannot.
        let hex: String = [7u8; 32].iter().map(|b| format!("{b:02x}")).collect();
        let reopened = SecretRedactionStore::with_key_material(
            dir.path(),
            Some(KeyMaterial::RawKey(hex))
        );
        assert_eq!(reopened.document()["vault"]["entries"], 1);
        let wrong_kind = passphrase_store(dir.path(), "passphrase");
        let doc = wrong_kind.document();
        assert_eq!(doc["vault"]["locked"], true);
        assert!(doc["vault"]["error"].as_str().unwrap().contains("raw key"), "{doc}");

        let invalid = SecretRedactionStore::with_key_material(
            dir.path(),
            Some(KeyMaterial::RawKey("too-short".into())),
        );
        let doc = invalid.document();
        assert_eq!(doc["vault"]["locked"], true);
        assert!(doc["vault"]["error"].as_str().unwrap().contains("32 bytes"), "{doc}");
    }

    #[test]
    fn encrypted_config_without_key_still_loads_and_masks() {
        // Operator removed the env key after enabling encrypted storage:
        // config must survive (not reset to defaults), vault reports
        // locked, and masking remains available fail-closed.
        let dir = tempfile::tempdir().unwrap();
        let store = passphrase_store(dir.path(), "passphrase");
        store.replace(encrypted_cfg()).unwrap();
        encrypted_request(&store, "", "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789");
        let no_key = SecretRedactionStore::with_key_material(dir.path(), None);
        assert_eq!(no_key.get().storage, "encrypted");
        assert!(no_key.get().enabled);
        let doc = no_key.document();
        assert_eq!(doc["vault"]["configured"], true, "vault file exists");
        assert_eq!(doc["vault"]["locked"], true);
        assert_eq!(doc["vault"]["needs_passphrase"], true);
        assert!(doc["vault"]["error"].as_str().unwrap().contains("no key is configured"));
    }

    #[test]
    fn settings_passphrase_creates_unlocks_and_relocks_on_restart() {
        let dir = tempfile::tempdir().unwrap();
        let secret = "sk-proj-settingsvaultsecret1234567890";
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        let doc = store.document();
        assert_eq!(doc["vault"]["vault_exists"], false);
        assert_eq!(doc["vault"]["needs_passphrase"], true);
        assert_eq!(doc["vault"]["configured"], false);
        // Encrypted storage is refused until the passphrase is set.
        assert_eq!(store.replace(encrypted_cfg()).unwrap_err().status, 422);
        // First enable sets the passphrase; too short is refused and
        // creates nothing.
        assert_eq!(store.unlock_vault("short".into()).unwrap_err().status, 400);
        assert!(!dir.path().join(VAULT_FILE_NAME).exists());
        store.unlock_vault("settings passphrase".into()).unwrap();
        let doc = store.document();
        assert_eq!(doc["vault"]["key_source"], "settings");
        assert_eq!(doc["vault"]["locked"], false);
        assert_eq!(doc["vault"]["vault_exists"], true);
        assert_eq!(doc["vault"]["needs_passphrase"], false);
        // Already unlocked is a conflict, not a silent re-key.
        assert_eq!(
            store.unlock_vault("settings passphrase".into()).unwrap_err().status,
            409
        );
        store.replace(encrypted_cfg()).unwrap();
        let (masked, _) = encrypted_request(&store, "key_1", &format!("use {secret} please"));
        let label = masked
            .split_whitespace()
            .find(|w| w.starts_with("[SECRET:"))
            .unwrap()
            .to_string();
        let on_disk = std::fs::read_to_string(dir.path().join(VAULT_FILE_NAME)).unwrap();
        assert!(!on_disk.contains("settings passphrase"), "passphrase never on disk");
        assert!(!on_disk.contains(secret));

        // Restart: no environment key, vault locked, settings can unlock.
        let restarted = SecretRedactionStore::with_key_material(dir.path(), None);
        let doc = restarted.document();
        assert_eq!(doc["vault"]["locked"], true);
        assert_eq!(doc["vault"]["needs_passphrase"], true);
        assert_eq!(doc["vault"]["configured"], true);
        // Already-encrypted storage + locked vault: an unrelated edit
        // (TTL) still saves; only switching into encrypted is gated.
        let mut edit = restarted.get();
        assert_eq!(edit.storage, "encrypted");
        edit.vault_ttl_hours = 48;
        restarted.replace(edit).unwrap();
        assert_eq!(restarted.get().vault_ttl_hours, 48);
        let sealed_before = std::fs::read(dir.path().join(VAULT_FILE_NAME)).unwrap();
        assert_eq!(
            restarted.unlock_vault("wrong passphrase".into()).unwrap_err().status,
            401
        );
        assert_eq!(
            std::fs::read(dir.path().join(VAULT_FILE_NAME)).unwrap(),
            sealed_before,
            "wrong passphrase never overwrites the vault"
        );
        restarted.unlock_vault("settings passphrase".into()).unwrap();
        let (_, vault) = encrypted_request(&restarted, "key_1", "what was that key?");
        assert_eq!(
            vault.restore_text(&format!("it was {label}")),
            format!("it was {secret}")
        );

        // Lock wipes the in-memory key; unlock restores access.
        restarted.lock_vault().unwrap();
        assert_eq!(restarted.document()["vault"]["locked"], true);
        assert_eq!(restarted.document()["vault"]["key_source"], Value::Null);
        restarted.unlock_vault("settings passphrase".into()).unwrap();
        assert_eq!(restarted.document()["vault"]["locked"], false);
    }

    #[test]
    fn settings_unlock_throttles_and_rejects_raw_key_vaults() {
        // Low-iteration vault file so five wrong attempts stay fast.
        let dir = tempfile::tempdir().unwrap();
        let salt = random_bytes::<16>().to_vec();
        let key = derive_key("right passphrase", &salt, 1);
        let (nonce, ciphertext) = seal(&key, b"[]");
        let file = VaultFile {
            version: 1,
            kdf: Some(VaultKdf {
                algo: "pbkdf2-hmac-sha256".into(),
                salt: b64(&salt),
                iterations: 1,
            }),
            nonce: b64(&nonce),
            ciphertext: b64(&ciphertext),
        };
        std::fs::write(
            dir.path().join(VAULT_FILE_NAME),
            serde_json::to_string(&file).unwrap(),
        )
        .unwrap();
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        for _ in 0..5 {
            assert_eq!(
                store.unlock_vault("wrong passphrase".into()).unwrap_err().status,
                401
            );
        }
        // Even the right passphrase is throttled after repeated failures.
        assert_eq!(
            store.unlock_vault("right passphrase".into()).unwrap_err().status,
            429
        );

        // A raw-key vault cannot be opened by a settings passphrase.
        let dir = tempfile::tempdir().unwrap();
        let raw = SecretRedactionStore::with_key_material(
            dir.path(),
            Some(KeyMaterial::RawKey(b64(&[9u8; 32]))),
        );
        raw.replace(encrypted_cfg()).unwrap();
        encrypted_request(&raw, "", "sk-proj-rawkeyvaultsecret1234567890");
        // Environment-unlocked vaults cannot be locked from settings.
        assert_eq!(raw.lock_vault().unwrap_err().status, 409);
        let restarted = SecretRedactionStore::with_key_material(dir.path(), None);
        assert_eq!(restarted.document()["vault"]["needs_passphrase"], false);
        assert_eq!(
            restarted.unlock_vault("any passphrase".into()).unwrap_err().status,
            422
        );
    }

    #[test]
    fn rekey_wrong_passphrase_throttles_like_unlock() {
        // Rekey verifies the same passphrase as unlock, so it must
        // feed the same throttle instead of allowing unlimited guesses
        // against an unlocked vault. Low-iteration vault file so five
        // wrong attempts stay fast.
        let dir = tempfile::tempdir().unwrap();
        let salt = random_bytes::<16>().to_vec();
        let key = derive_key("right passphrase", &salt, 1);
        let (nonce, ciphertext) = seal(&key, b"[]");
        let file = VaultFile {
            version: 1,
            kdf: Some(VaultKdf {
                algo: "pbkdf2-hmac-sha256".into(),
                salt: b64(&salt),
                iterations: 1,
            }),
            nonce: b64(&nonce),
            ciphertext: b64(&ciphertext),
        };
        std::fs::write(
            dir.path().join(VAULT_FILE_NAME),
            serde_json::to_string(&file).unwrap(),
        )
        .unwrap();
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        store.unlock_vault("right passphrase".into()).unwrap();
        for _ in 0..5 {
            assert_eq!(
                store
                    .rekey_vault("wrong passphrase".into(), "new passphrase".into())
                    .unwrap_err()
                    .status,
                401
            );
        }
        // Even the right current passphrase is throttled, and the
        // vault stays unlocked under the original passphrase.
        assert_eq!(
            store
                .rekey_vault("right passphrase".into(), "new passphrase".into())
                .unwrap_err()
                .status,
            429
        );
        assert_eq!(store.document()["vault"]["locked"], false);
    }

    #[test]
    fn vault_passphrase_kdf_is_single_flight() {
        // Unlock/rekey derive under the vault mutex, so derivations
        // serialize — but excess requests used to queue on that mutex
        // inside their async handlers, blocking runtime workers while
        // the queue drained. A busy gate must refuse at once with 429
        // (no verdict, no failed guess recorded), and release after.
        // Low-iteration vault file so the real derivations stay fast.
        let dir = tempfile::tempdir().unwrap();
        let salt = random_bytes::<16>().to_vec();
        let key = derive_key("right passphrase", &salt, 1);
        let (nonce, ciphertext) = seal(&key, b"[]");
        let file = VaultFile {
            version: 1,
            kdf: Some(VaultKdf {
                algo: "pbkdf2-hmac-sha256".into(),
                salt: b64(&salt),
                iterations: 1,
            }),
            nonce: b64(&nonce),
            ciphertext: b64(&ciphertext),
        };
        std::fs::write(
            dir.path().join(VAULT_FILE_NAME),
            serde_json::to_string(&file).unwrap(),
        )
        .unwrap();
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        store
            .vault_kdf_in_flight
            .store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(
            store.unlock_vault("right passphrase".into()).unwrap_err().status,
            429
        );
        assert_eq!(store.document()["vault"]["locked"], true);
        store
            .vault_kdf_in_flight
            .store(false, std::sync::atomic::Ordering::Release);
        store.unlock_vault("right passphrase".into()).unwrap();
        // Rekey shares the gate, and a completed attempt releases it:
        // the wrong-passphrase verdict below is 401, not a stuck 429.
        store
            .vault_kdf_in_flight
            .store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(
            store
                .rekey_vault("right passphrase".into(), "new passphrase".into())
                .unwrap_err()
                .status,
            429
        );
        store
            .vault_kdf_in_flight
            .store(false, std::sync::atomic::Ordering::Release);
        assert_eq!(
            store
                .rekey_vault("wrong passphrase".into(), "new passphrase".into())
                .unwrap_err()
                .status,
            401
        );
    }

    #[test]
    fn vault_handlers_429_at_once_when_kdf_slot_and_writer_gate_busy() {
        // Admission must be reachable from HTTP: the handlers
        // used to enter writer_with_proof (blocking writer-gate
        // mutex) before the store's single-flight check, so
        // excess unlock/rekey requests queued on the gate
        // unbounded, blocking runtime workers, and never got
        // the 429. With the slot busy AND the gate held by
        // another thread, both handlers must still answer 429
        // at once; saturation records no failed guess, so the
        // right passphrase still unlocks afterwards.
        // Low-iteration vault file so the real derivation is fast.
        let dir = tempfile::tempdir().unwrap();
        let salt = random_bytes::<16>().to_vec();
        let key = derive_key("right passphrase", &salt, 1);
        let (nonce, ciphertext) = seal(&key, b"[]");
        let file = VaultFile {
            version: 1,
            kdf: Some(VaultKdf {
                algo: "pbkdf2-hmac-sha256".into(),
                salt: b64(&salt),
                iterations: 1,
            }),
            nonce: b64(&nonce),
            ciphertext: b64(&ciphertext),
        };
        std::fs::write(
            dir.path().join(VAULT_FILE_NAME),
            serde_json::to_string(&file).unwrap(),
        )
        .unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let token = state.auth.login("CHANGEME").unwrap();
        // The gate is process-global: serialize against other
        // gate-holding tests, then hold it from another thread
        // (same-thread holding is reentrant and would not queue
        // the handlers even before the fix).
        let _serial = crate::server::backup::restore_gate_test_serial();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let gate_holder = std::thread::spawn(move || {
            let _gate = crate::server::backup::restore_writer_gate();
            let _ = held_tx.send(());
            let _ = release_rx.recv();
        });
        if held_rx
            .recv_timeout(std::time::Duration::from_secs(90))
            .is_err()
        {
            // Never leak the process-global gate into sibling
            // tests: the release is buffered, so the holder
            // drops the gate as soon as it acquires it.
            let _ = release_tx.send(());
            let _ = gate_holder.join();
            panic!("writer gate holder never acquired the gate");
        }
        state
            .secret_redaction
            .vault_kdf_in_flight
            .store(true, std::sync::atomic::Ordering::Release);
        let (tx, rx) = std::sync::mpsc::channel();
        let requests = {
            let state = state.clone();
            let token = token.clone();
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let headers = || {
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        axum::http::header::AUTHORIZATION,
                        format!("Bearer {token}").parse().unwrap(),
                    );
                    headers
                };
                let statuses = runtime.block_on(async {
                    let mut statuses = Vec::new();
                    // Five saturations: if any counted as a
                    // failed guess, the throttle would lock
                    // passphrase entry for a minute.
                    for _ in 0..5 {
                        let response = unlock_vault(
                            State(state.clone()),
                            headers(),
                            axum::body::Bytes::from(
                                r#"{"passphrase":"wrong passphrase"}"#,
                            ),
                        )
                        .await;
                        statuses.push(response.status().as_u16());
                    }
                    let response = rekey_vault(
                        State(state.clone()),
                        headers(),
                        axum::body::Bytes::from(
                            r#"{"current_passphrase":"right passphrase","new_passphrase":"new passphrase"}"#,
                        ),
                    )
                    .await;
                    statuses.push(response.status().as_u16());
                    statuses
                });
                let _ = tx.send(statuses);
            })
        };
        // The gate is still held here: a queued request could
        // not answer at all, so answering proves no queueing.
        // Record the outcome, then release everything before
        // asserting, so a regression fails cleanly instead of
        // leaking the held gate into sibling tests.
        let saturated = rx.recv_timeout(std::time::Duration::from_secs(10));
        let _ = release_tx.send(());
        gate_holder.join().unwrap();
        requests.join().unwrap();
        state
            .secret_redaction
            .vault_kdf_in_flight
            .store(false, std::sync::atomic::Ordering::Release);
        assert_eq!(
            saturated.expect(
                "saturated vault handlers must 429 without queueing on the writer gate"
            ),
            vec![429, 429, 429, 429, 429, 429]
        );
        // No failed guess was recorded: the right passphrase
        // unlocks through the handler (proof rechecked inside
        // the now-free gate), and the admitted attempt releases
        // the slot, so a repeat is the 409 already-unlocked
        // verdict, not a stuck 429.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let headers = || {
            let mut headers = HeaderMap::new();
            headers.insert(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            );
            headers
        };
        let unlocked = runtime.block_on(unlock_vault(
            State(state.clone()),
            headers(),
            axum::body::Bytes::from(r#"{"passphrase":"right passphrase"}"#),
        ));
        assert_eq!(unlocked.status().as_u16(), 200);
        assert_eq!(
            state.secret_redaction.document()["vault"]["locked"],
            false
        );
        let again = runtime.block_on(unlock_vault(
            State(state.clone()),
            headers(),
            axum::body::Bytes::from(r#"{"passphrase":"right passphrase"}"#),
        ));
        assert_eq!(again.status().as_u16(), 409);
    }

    #[test]
    fn unreadable_vault_does_not_ask_for_passphrase() {
        // A directory where the vault file belongs reads as an I/O
        // error, not "no vault": status must not offer a passphrase
        // field that can only fail.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(VAULT_FILE_NAME)).unwrap();
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        let doc = store.document();
        assert_eq!(doc["vault"]["vault_exists"], true);
        assert_eq!(doc["vault"]["needs_passphrase"], false);
        assert!(doc["vault"]["error"].as_str().unwrap().contains("cannot be read"), "{doc}");
        assert_eq!(
            store.unlock_vault("any passphrase".into()).unwrap_err().status,
            500
        );
        assert_eq!(store.document()["vault"]["needs_passphrase"], false);
    }

    #[cfg(unix)]
    #[test]
    fn failed_vault_create_rolls_back_existence_flags() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = SecretRedactionStore::with_key_material(dir.path(), None);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let result = store.unlock_vault("settings passphrase".into());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        if result.is_err() {
            // Skipped when running as root, where 0o500 still writes.
            let doc = store.document();
            assert_eq!(doc["vault"]["vault_exists"], false, "{doc}");
            assert_eq!(doc["vault"]["configured"], false, "{doc}");
            assert_eq!(doc["vault"]["needs_passphrase"], true, "{doc}");
        }
    }

    #[test]
    fn block4_counters_wait_for_restore_writer_gate() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // B2: counter persist writes the whole config document;
        // ungated it resurrects the pre-restore config over a
        // restore in flight.
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(SecretRedactionStore::new(dir.path()));
        let mut c = cfg();
        c.mode = "block".into();
        store.replace(c).unwrap();
        let gate = crate::server::backup::restore_writer_gate();
        let (tx, rx) = std::sync::mpsc::channel();
        let writer = {
            let store = store.clone();
            std::thread::spawn(move || {
                store.record_detections(&["openai".into()]);
                let _ = tx.send(());
            })
        };
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(500)).is_err(),
            "counter writer must wait out a restore in flight"
        );
        // Restored config under the gate: mode vault, no counters.
        let mut restored = store.get();
        restored.mode = "vault".into();
        restored.counters.clear();
        std::fs::write(
            dir.path().join(FILE_NAME),
            serde_json::to_string_pretty(&restored).unwrap(),
        )
        .unwrap();
        store.reload();
        drop(gate);
        rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap();
        writer.join().unwrap();
        let after = store.get();
        assert_eq!(after.mode, "vault", "pre-restore config resurrected");
        assert_eq!(after.counters.get("openai"), Some(&1));
        let reloaded = SecretRedactionStore::new(dir.path());
        assert_eq!(reloaded.get().mode, "vault");
        assert_eq!(reloaded.get().counters.get("openai"), Some(&1));
    }

    #[test]
    fn block7_replace_merged_checked_waits_for_gate_and_merges_on_restored() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // Eli BLOCK7 major: the production PUT writer was
        // ungated (only the test-used `replace` was gated), so
        // it merged onto the pre-restore document and persisted
        // it over the restored one; the admin-downgrade check
        // also judged the pre-restore document.
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(SecretRedactionStore::new(dir.path()));
        let mut c = cfg();
        c.mode = "vault".into();
        store.replace(c).unwrap();
        let gate = crate::server::backup::restore_writer_gate();
        let (tx, rx) = std::sync::mpsc::channel();
        let writer = {
            let store = store.clone();
            std::thread::spawn(move || {
                // Admin patch weakening mode block -> vault: a
                // no-op against the pre-restore document, a
                // downgrade against the restored one.
                let patch: Map<String, Value> =
                    serde_json::from_value(json!({"mode": "vault"})).unwrap();
                let _ = tx.send(
                    store
                        .replace_merged_checked(&patch, true)
                        .map(|saved| saved.mode)
                        .map_err(|e| e.status),
                );
            })
        };
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(500)).is_err(),
            "production config writer must wait out a restore in flight"
        );
        // Restored config under the gate: mode block.
        let mut restored = store.get();
        restored.mode = "block".into();
        std::fs::write(
            dir.path().join(FILE_NAME),
            serde_json::to_string_pretty(&restored).unwrap(),
        )
        .unwrap();
        store.reload();
        drop(gate);
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap(),
            Err(403),
            "downgrade judged against the restored document"
        );
        writer.join().unwrap();
        assert_eq!(store.get().mode, "block", "restored config resurrected over");
        // Operator patch after the gate merges onto restored.
        let patch: Map<String, Value> =
            serde_json::from_value(json!({"label_style": "masked"})).unwrap();
        let saved = store.replace_merged_checked(&patch, false).unwrap();
        assert_eq!(saved.mode, "block");
        assert_eq!(saved.label_style, "masked");
    }

    #[test]
    fn block7_vault_writers_wait_for_restore_gate() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // Writers x {restore, force-lock}: unlock, rekey, and
        // lock serialize with the gated section; a force-lock
        // inside it lands before a waiting unlock is judged
        // (the handler proof recheck then refuses stale
        // sessions — covered at the auth choke).
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(SecretRedactionStore::new(dir.path()));
        store.unlock_vault("vault passphrase".into()).unwrap();
        store.lock_vault().unwrap();
        for writer_name in ["unlock", "rekey", "lock"] {
            // Unlock phase leaves it unlocked for rekey; rekey
            // leaves it unlocked for lock.
            let gate = crate::server::backup::restore_writer_gate();
            let (tx, rx) = std::sync::mpsc::channel();
            let writer = {
                let store = store.clone();
                std::thread::spawn(move || {
                    let result = match writer_name {
                        "unlock" => store.unlock_vault("vault passphrase".into()),
                        "rekey" => store.rekey_vault(
                            "vault passphrase".into(),
                            "new vault passphrase".into(),
                        ),
                        _ => store.lock_vault(),
                    };
                    let _ = tx.send(result.map_err(|e| e.status));
                })
            };
            assert!(
                rx.recv_timeout(std::time::Duration::from_millis(500)).is_err(),
                "{writer_name} must wait out a restore in flight"
            );
            if writer_name == "unlock" {
                store.lock_vault_forced();
            }
            drop(gate);
            assert_eq!(
                rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap(),
                Ok(()),
                "{writer_name} applies after the gated section"
            );
            writer.join().unwrap();
        }
        // Final state: locked, opens only under the new passphrase.
        assert_eq!(store.document()["vault"]["locked"], true);
        assert_eq!(
            store.unlock_vault("vault passphrase".into()).unwrap_err().status,
            401
        );
        store.unlock_vault("new vault passphrase".into()).unwrap();
    }

    #[test]
    fn block7_vault_entry_persist_defers_across_gated_section() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // Entry seal/prune x {restore, force-lock}: while a
        // gated section runs, minted entries do not seal and a
        // prune does not rewrite the vault file; both land on
        // the next ungated persist.
        let dir = tempfile::tempdir().unwrap();
        let store = SecretRedactionStore::new(dir.path());
        store.unlock_vault("vault passphrase".into()).unwrap();
        // The gate is process-wide: another parallel test may
        // hold it, deferring the seal. Retry without holding
        // the vault lock across the wait.
        let upsert_retry = |label: &str, secret: &str, ttl: u64, now: u64| {
            let deadline =
                std::time::Instant::now() + std::time::Duration::from_secs(90);
            loop {
                let result = {
                    let mut vault = store.vault.lock().unwrap();
                    vault.upsert(
                        "owner",
                        &[(label.into(), secret.into(), "generic".into())],
                        ttl,
                        now,
                    )
                };
                match result {
                    Ok(()) => break,
                    Err(e) if std::time::Instant::now() < deadline => {
                        let _ = e;
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    Err(e) => panic!("upsert never sealed: {e}"),
                }
            }
        };
        upsert_retry("label-a", "secret-a", 0, 1_000);
        let sealed_before =
            std::fs::read(dir.path().join(VAULT_FILE_NAME)).unwrap();
        // The gated section must run on another thread: the
        // owner thread itself may seal (held-by-other semantics,
        // for composites the caller owns), so holding the gate
        // here would not defer anything.
        let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let gate_holder = std::thread::spawn(move || {
            let _gate = crate::server::backup::restore_writer_gate();
            acquired_tx.send(()).unwrap();
            let _ = release_rx.recv();
        });
        acquired_rx
            .recv_timeout(std::time::Duration::from_secs(90))
            .unwrap();
        {
            let mut vault = store.vault.lock().unwrap();
            assert!(
                vault
                    .upsert(
                        "owner",
                        &[("label-b".into(), "secret-b".into(), "generic".into())],
                        24,
                        2_000,
                    )
                    .is_err(),
                "upsert must defer across a gated section"
            );
            // Prune of the expired entry stays in memory only.
            assert!(vault.snapshot("owner", 2_000).is_some());
        }
        assert_eq!(
            std::fs::read(dir.path().join(VAULT_FILE_NAME)).unwrap(),
            sealed_before,
            "vault file rewritten across a gated section"
        );
        drop(release_tx);
        gate_holder.join().unwrap();
        upsert_retry("label-b", "secret-b", 24, 2_000);
        assert_ne!(
            std::fs::read(dir.path().join(VAULT_FILE_NAME)).unwrap(),
            sealed_before,
            "deferred seal lands after the gated section"
        );
    }

    #[test]
    fn config_round_trips_and_counters_survive_put() {
        let dir = tempfile::tempdir().unwrap();
        let store = SecretRedactionStore::new(dir.path());
        let mut c = cfg();
        c.mode = "block".into();
        store.replace(c).unwrap();
        store.record_detections(&["openai".into(), "openai".into()]);
        let mut next = store.get();
        next.mode = "vault".into();
        next.counters.clear(); // a panel save must not zero history
        let saved = store.replace(next).unwrap();
        assert_eq!(saved.counters.get("openai"), Some(&2));
        let reloaded = SecretRedactionStore::new(dir.path()).get();
        assert_eq!(reloaded.mode, "vault");
        assert!(reloaded.enabled);
        assert_eq!(reloaded.counters.get("openai"), Some(&2));
    }

    #[test]
    fn config_persist_preserves_unknown_fields_instead_of_dropping_them() {
        // Unknown/future fields (top level, categories, overrides):
        // a save must refuse and leave the file byte-identical
        // (memory unpublished), like the sibling stores.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let stored = r#"{"enabled":true,"mode":"vault","storage":"ram","vault_ttl_hours":24,"label_style":"generic","categories":{"provider_keys":true,"generic":true,"passwords":true,"pii":false,"future_category":true},"restore_tool_args":true,"restore_tool_args_migrated":true,"counters":{},"overrides":{"key_1":{"enabled":true,"future_override":1}},"future_top_field":1}"#;
        std::fs::write(&path, stored).unwrap();
        let store = SecretRedactionStore::new(dir.path());
        let mut next = store.get();
        next.mode = "block".into();
        let err = store.replace(next).unwrap_err();
        for label in [
            "future_top_field",
            "categories.future_category",
            "overrides.future_override",
        ] {
            assert!(err.message.contains(label), "{label} missing from {}", err.message);
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), stored);
        assert_eq!(store.get().mode, "vault", "memory unpublished");
        // A known-only document persists.
        std::fs::write(
            &path,
            r#"{"enabled":true,"mode":"vault","storage":"ram","vault_ttl_hours":24,"label_style":"generic","categories":{"provider_keys":true},"restore_tool_args":true,"restore_tool_args_migrated":true,"counters":{},"overrides":{}}"#,
        )
        .unwrap();
        let store = SecretRedactionStore::new(dir.path());
        let mut next = store.get();
        next.mode = "block".into();
        store.replace(next).unwrap();
        assert_eq!(store.get().mode, "block");
    }

    #[test]
    fn credential_family_one_list_embedded_and_mask_detection() {
        // Families the seeding/backup lists used to miss.
        for name in [
            "subscription-key", "Ocp-Apim-Subscription-Key", "otp",
            "otp_code", "dsn", "database_dsn", "access_key", "signing",
            "auth_code", "pin", "pwd", "x-api-key",
        ] {
            assert!(credential_shaped_name(name), "{name}");
            assert!(secret_key_kind(name).is_some(), "{name}");
        }
        assert!(credential_shaped_name("username"));
        for name in ["author", "footprint", "shipping", "model", "temperature"] {
            assert!(!credential_shaped_name(name), "{name}");
        }
        // Structured values under the new families mask.
        let mut body = json!({"messages": [{"role": "user", "content": "hi"}],
            "metadata": {"subscription_key": "subcanary123456",
                         "otp": "918273", "dsn": "postgres://u:dsncanary@h/db"}});
        mask(&mut body, &cfg());
        let text = body.to_string();
        for canary in ["subcanary123456", "918273", "dsncanary"] {
            assert!(!text.contains(canary), "{text}");
        }
        // Embedded shapes mid-string mask; prose and glued words do not.
        let masked = mask_embedded_credential_shapes(
            "note key sk-livecanary123456 and Bearer bearercanary123 end",
        );
        assert!(!masked.contains("livecanary"), "{masked}");
        assert!(!masked.contains("bearercanary"), "{masked}");
        assert!(masked.starts_with("note key "), "{masked}");
        assert_eq!(
            mask_embedded_credential_shapes("Bearer authentication required"),
            "Bearer authentication required"
        );
        assert_eq!(
            mask_embedded_credential_shapes("xsk-livecanary123456"),
            "xsk-livecanary123456"
        );
        // Mode-flip detection: extras value + settings egress.
        assert!(document_carries_masked_secret(
            r#"{"c1":{"headers":[{"name":"X-Custom","value":"sk****"}]}}"#
        ));
        assert!(document_carries_masked_secret(
            r#"{"proxy_defaults":{"egress_proxy_url":"http://****@proxy.internal:8080"}}"#
        ));
        assert!(document_carries_masked_secret(
            r#"{"subscription_key":"su****"}"#
        ));
        assert!(!document_carries_masked_secret(
            r#"{"proxy_defaults":{"egress_proxy_url":"http://proxy.internal:8080"}}"#
        ));
        // Short known secrets seed (floor 4, not 8).
        let mut vault = Vault::default();
        seed_known_secret(&mut vault, "hunter2", "gateway", &HashSet::new());
        assert_eq!(vault.entries.len(), 1);
        assert!(!vault.exact_mask_text("pw hunter2 ok").contains("hunter2"));
    }

    #[test]
    fn secret_family_canary_corpus_names_spellings_surfaces() {
        // Generated corpus (Eli BLOCK3 item 6): every name variant
        // the divergent lists used to split on, crossed with every
        // assignment spelling, must mask on every surface —
        // structured value, nested object/array leaf, and embedded
        // assignment in prose. One predicate decides everywhere.
        let names = [
            "auth", "auth.value", "auth_token", "tokens", "token",
            "signature", "key", "keys", "private", "private_key",
            "webhook", "webhook_url", "connection_string",
            "encryption_key", "master_key", "hmac_key", "signing_key",
            "session_key", "secret_key", "access_key", "api_key",
            "client_secret", "refresh_token", "authorization",
            "cookie", "credential", "credentials", "password",
            "db_password", "pin", "otp", "dsn", "subscription_key",
            "x-api-key", "encryptionKey", "masterKey", "HMACKey",
            "encryptionkey", "bearer", "jwt", "salt", "username",
            "session", "auth_code", "signing",
            // First-segment family and exception names carrying a
            // credential signal (exception must not win).
            "key_value", "salt_value", "hmac_value", "code_value",
            "sig_value", "secret_public_key", "token_cache_key",
            "pin_public_key", "otp_cache_key", "code_public_key",
            "salt_public_key", "username_value", "app_salt",
            "request_hmac", "basic_auth", "db_username",
        ];
        let canary = "Canary9f8e7d6c5b4a3210";
        for name in names {
            assert!(credential_shaped_name(name), "predicate: {name}");
            assert!(secret_key_kind(name).is_some(), "structured kind: {name}");
            // Structured: bare value, nested object leaf, array leaf.
            for value in [
                json!(canary),
                json!({ "value": canary }),
                json!({ "nested": { "leaf": canary } }),
                json!([canary]),
            ] {
                let mut body = json!({ "metadata": { name: value } });
                mask(&mut body, &cfg());
                assert!(
                    !body.to_string().contains(canary),
                    "structured {name} = {body}"
                );
            }
            // Embedded assignment spellings: bare/quoted name,
            // space/tab separators, quoted value with spaces, and
            // the full secret charset unquoted.
            let spellings = [
                format!("{name}={canary}"),
                format!("{name}: {canary}"),
                format!("{name} = \"{canary}\""),
                format!("\"{name}\": \"{canary}\""),
                format!("'{name}': '{canary}'"),
                format!("{name}:\t{canary}"),
                format!("{name}\t=\t{canary}"),
                format!("{name} = 'canary phrase 9f8e7d6c'"),
                format!("{name}=Canary+9f/8e=7d~6c!5b@4a#3"),
                format!("{name}:\n\t{canary}"),
                format!("\\\"{name}\\\": \\\"{canary}\\\""),
            ];
            for spelling in spellings {
                let mut body = json!({
                    "messages": [{ "role": "user", "content": spelling }]
                });
                mask(&mut body, &cfg());
                let text = body["messages"][0]["content"].as_str().unwrap();
                assert!(
                    !text.contains(canary)
                        && !text.contains("canary phrase")
                        && !text.contains("9f/8e"),
                    "embedded {name}: {spelling:?} -> {text}"
                );
            }
        }
        // Whole-value spellings for URL/connection-string secrets:
        // separators inside the value must not truncate it.
        for spelling in [
            "webhook_url=https://hooks.example/services/T1/B2/canary9f8e7d6c?x=1&y=2",
            "connection_string=Server=db;User Id=app;Password=canary9f8e7d6c",
            "dsn: postgres://app:canary9f8e7d6c@db.internal/app",
            "{\"auth\": {\"value\": \"canary9f8e7d6c\"}}",
            "tokens: [\"canary9f8e7d6c\", \"other\"]",
            "\"credentials\": {\"user\": \"app\", \"password\": \"canary9f8e7d6c\"}",
            "tokens:\n  - canary9f8e7d6c\n  - othercanary123",
        ] {
            let mut body = json!({
                "messages": [{ "role": "user", "content": spelling }]
            });
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            assert!(
                !text.contains("canary9f8e7d6c") && !text.contains("othercanary123"),
                "{spelling} -> {text}"
            );
        }
        // Numeric password-family values mask; numeric neighbours
        // and non-secret key identifiers stay readable.
        let mut body = json!({ "metadata": {
            "pin": 987654, "otp": 123456,
            "session_window": 3600, "public_key": "publicmaterial789",
            "prompt_cache_key": "cache-group-789",
            "idempotency_key": "idem-789012",
            "monkey": "banana789012", "author": "someone123",
        }});
        mask(&mut body, &cfg());
        let text = body.to_string();
        assert!(!text.contains("987654"), "{text}");
        assert!(!text.contains("123456"), "{text}");
        for kept in [
            "3600", "publicmaterial789", "cache-group-789",
            "idem-789012", "banana789012", "someone123",
        ] {
            assert!(text.contains(kept), "kept {kept}: {text}");
        }
        // Schema metadata under a secret-named property survives;
        // its default does not.
        let mut body = json!({ "metadata": { "api_key": {
            "type": "string", "description": "the api key",
            "default": canary,
        }}});
        mask(&mut body, &cfg());
        let text = body.to_string();
        assert!(!text.contains(canary), "{text}");
        assert!(text.contains("\"string\""), "{text}");
    }

    #[test]
    fn block4_secret_family_yaml_encoded_seeding_corpus() {
        // Eli BLOCK4 S1-S5 + majors: family spellings crossed with
        // structured / embedded / YAML surfaces. One predicate and
        // one assignment grammar decide everywhere.
        let canary = "Canary9f8e7d6c5b4a3210";
        let names = [
            "x-auth",
            "my_auth",
            "x-login",
            "x-salt",
            "x-hmac",
            "backup_codes",
            "codes",
            "pins",
            "pass",
            "db_pass",
            "mnemonic",
            "seed_phrase",
            "csrf",
            "x-csrf",
            "xsrf_token",
            "recovery_codes",
            "user_pins",
            "proxy_pass",
        ];
        for name in names {
            assert!(credential_shaped_name(name), "predicate: {name}");
            for value in [json!(canary), json!([canary]), json!({"value": canary})] {
                let mut body = json!({ "metadata": { name: value } });
                mask(&mut body, &cfg());
                assert!(
                    !body.to_string().contains(canary),
                    "structured {name}: {body}"
                );
            }
            for spelling in [
                format!("{name}={canary}"),
                format!("{name}: {canary}"),
                format!("\"{name}\": \"{canary}\""),
            ] {
                let mut body = json!({"messages":[{"role":"user","content":spelling}]});
                mask(&mut body, &cfg());
                let text = body["messages"][0]["content"].as_str().unwrap();
                assert!(
                    !text.contains(canary),
                    "embedded {name}: {spelling:?} -> {text}"
                );
            }
        }
        for name in [
            "author", "shipping", "monkey", "compass", "bypass", "status", "model",
        ] {
            assert!(!credential_shaped_name(name), "negative predicate: {name}");
        }
        // S2 YAML grammar.
        for spelling in [
            format!("tokens:\n- {canary}\n- othercanary123"),
            format!("tokens:\n  - value: {canary}"),
            format!("auth:\n  value: {canary}\n  type: bearer\nother: 1"),
            format!("api_key: # set this\n  {canary}"),
            format!("api_key: # set this\n{canary}"),
            format!("api_key: |\n  {canary}\n  secondline123\nother: 1"),
            format!("api_key: >-\n  {canary}\n  secondline123"),
            format!("credentials:\n  user: app\n  password: {canary}"),
        ] {
            let mut body = json!({"messages":[{"role":"user","content":spelling}]});
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            assert!(
                !text.contains(canary)
                    && !text.contains("othercanary123")
                    && !text.contains("secondline123"),
                "yaml {spelling:?} -> {text}"
            );
        }
        // S3 quoted/spaced/indexed/encoded names, brace/angle values.
        for spelling in [
            format!("\"api key\": \"{canary}\""),
            format!("'api key' = '{canary}'"),
            format!("api key = {canary}"),
            format!("access token: {canary}"),
            format!("api_keys[0]={canary}"),
            format!("tokens[0]: {canary}"),
            format!("api_key[\"primary\"] = {canary}"),
            format!("[\"api_key\"] = {canary}"),
            format!("api%5Fkey={canary}"),
            format!("api%2Dkey: {canary}"),
            format!("\"\\u0061pi_key\": \"{canary}\""),
            format!("api\\u005fkey={canary}"),
            format!("api_key=\"{{{canary}}}\""),
            format!("api_key=\"<{canary}>\""),
            format!("api_key=<{canary}>"),
            format!("api_key={{{canary}}}"),
        ] {
            let mut body = json!({"messages":[{"role":"user","content":spelling}]});
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            assert!(!text.contains(canary), "s3 {spelling:?} -> {text}");
        }
        for value in [format!("<{canary}>"), format!("{{{canary}}}")] {
            let mut body = json!({"metadata": {"api_key": value}});
            mask(&mut body, &cfg());
            assert!(
                !body.to_string().contains(canary),
                "structured brace/angle: {body}"
            );
        }
        // Majors: numeric generic, short unquoted, delimiter inside
        // the value, placeholder substring, description exemption.
        let mut body = json!({"metadata": {
            "api_key": 123456789, "token": 987654321,
            "session_window": 3600, "token_count": 12345,
            "status_code": 200,
            "api_key_description": {"description": canary},
            "password": {"description": canary, "title": canary, "type": "string"},
        }});
        mask(&mut body, &cfg());
        let text = body.to_string();
        for gone in ["123456789", "987654321", canary] {
            assert!(!text.contains(gone), "numeric/description {gone}: {text}");
        }
        for kept in ["3600", "12345", "200", "string"] {
            assert!(text.contains(kept), "kept {kept}: {text}");
        }
        for spelling in [
            "api_key=abc123".to_string(),
            "token: abc123".to_string(),
            "api_key: 123456".to_string(),
            "password=Canary9f;8e7d6c".to_string(),
            "api_key=Canary9f,8e7d6c".to_string(),
            "api_key=Canary9f|8e7d6c".to_string(),
            "token=Canary9f&8e7d6c".to_string(),
            "api_key=\"sk-examplecanary123456\"".to_string(),
            "api_key=placeholdercanary123456".to_string(),
            "password=changemecanary123456".to_string(),
        ] {
            let mut body = json!({"messages":[{"role":"user","content":spelling}]});
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            for gone in [
                "abc123",
                "123456",
                "8e7d6c",
                "examplecanary",
                "placeholdercanary",
                "changemecanary",
            ] {
                assert!(!text.contains(gone), "major {spelling:?} -> {text}");
            }
        }
        // Real placeholders stay readable.
        let mut body = json!({"messages":[{"role":"user","content":
            "api_key = \"your-api-key-here\" password = \"<your-password>\" token = \"${API_TOKEN}\""}]});
        let vault = mask(&mut body, &cfg());
        assert!(vault.is_empty(), "placeholders masked: {body}");
        // S5: exact-seeded secret as a JSON object key.
        let mut vault = Vault::default();
        seed_known_secret(&mut vault, canary, "gateway", &HashSet::new());
        let mut body = json!({ canary: {"nested": canary}, "plain": 1 });
        exact_mask_value(&mut body, &mut vault);
        assert!(!body.to_string().contains(canary), "exact key: {body}");
        // S4 seeding material: URL path/fragment/query tokens.
        let mut out = Vec::new();
        url_secret_material(
            "https://hooks.example/services/T12345678/B87654321/pathcanary9f8e7d6c?x=querycanary9f8e7d6c#fragcanary9f8e7d6c",
            &mut out,
        );
        for gone in [
            "pathcanary9f8e7d6c",
            "querycanary9f8e7d6c",
            "fragcanary9f8e7d6c",
        ] {
            assert!(out.iter().any(|v| v == gone), "{gone} not seeded: {out:?}");
        }
        assert!(
            !mask_embedded_credential_shapes("Bearer bearercanary").contains("bearercanary"),
            "short bearer token"
        );
        assert!(
            !mask_embedded_credential_shapes("note_key-ses_keycanary123").contains("ses_keycanary"),
            "session id after dash"
        );
        assert!(credential_shaped_name("oauth"), "oauth value/container");
        let mut out = Vec::new();
        url_secret_material(
            "https://api.example.com/v1/chat/completions?model=some-model-1",
            &mut out,
        );
        assert!(out.is_empty(), "ordinary URL seeded: {out:?}");
    }

    #[test]
    fn block5_secret_family_crossing_corpus() {
        // Eli BLOCK5 group2: plurals + ambiguous majors crossed
        // with structured / embedded / YAML / XML / scheme /
        // indexed-path spellings; one predicate + one grammar.
        let canary = "Canary9f8e7d6c5b4a3210";
        let names = [
            "logins", "usernames", "salts", "hmacs", "x-logins",
            "db_usernames", "creds", "db_creds", "sid", "session_sid",
            "x-sid", "oauth", "oauth2", "seed", "passkey", "passkeys",
        ];
        for name in names {
            assert!(credential_shaped_name(name), "predicate: {name}");
            for value in [json!(canary), json!([canary]), json!({"value": canary})] {
                let mut body = json!({ "metadata": { name: value } });
                mask(&mut body, &cfg());
                assert!(!body.to_string().contains(canary), "structured {name}: {body}");
            }
            for spelling in [
                format!("{name}={canary}"),
                format!("{name}: {canary}"),
                format!("\"{name}\": \"{canary}\""),
                format!("<{name}>{canary}</{name}>"),
                format!("{name}: &anchor {canary}"),
                format!("{name}: !!str {canary}"),
                format!("{name} = \"\"\"{canary}\"\"\""),
                format!("{name}[0].value = {canary}"),
            ] {
                let mut body = json!({"messages":[{"role":"user","content":spelling}]});
                mask(&mut body, &cfg());
                let text = body["messages"][0]["content"].as_str().unwrap();
                assert!(!text.contains(canary), "embedded {name}: {spelling:?} -> {text}");
            }
        }
        for name in ["author", "credits", "consider", "shipping", "monkey", "model"] {
            assert!(!credential_shaped_name(name), "negative predicate: {name}");
        }
        // YAML anchor/tag grammar, incl. anchored mapping + block.
        for spelling in [
            format!("api_key: &a {canary}"),
            format!("api_key: !!str {canary}"),
            format!("api_key: !secret {canary}"),
            format!("api_key: &a \"{canary}\""),
            format!("api_key: !!str '{canary}'"),
            format!("tokens:\n  - &a {canary}\n  - othercanary123"),
            format!("auth: &a\n  value: {canary}\nother: 1"),
            format!("api_key: !!str |\n  {canary}\n  secondline123"),
            format!("api_key: &a |\n  {canary}"),
            format!("x: &a {canary}\napi_key: *a"),
        ] {
            let mut body = json!({"messages":[{"role":"user","content":spelling}]});
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            assert!(
                !text.contains(canary) && !text.contains("othercanary123")
                    && !text.contains("secondline123"),
                "yaml {spelling:?} -> {text}"
            );
        }
        // Authorization schemes: Token/ApiKey join Bearer/Basic,
        // short digit-bearing tokens included; prose stays.
        for spelling in [
            format!("Authorization: Token {canary}"),
            format!("Authorization: ApiKey {canary}"),
            format!("Authorization: APIKey {canary}"),
            "authorization: token abc123".to_string(),
            "Authorization: Bearer abc123".to_string(),
            "Authorization: Basic dXNlcjpwYXNz".to_string(),
            format!("Bearer: {canary}"),
            "Basic: dXNlcjpwYXNz".to_string(),
            format!("Token {canary}"),
            format!("ApiKey {canary}"),
            format!("X-Api-Key: ApiKey {canary}"),
        ] {
            let mut body = json!({"messages":[{"role":"user","content":spelling}]});
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            for gone in [canary, "abc123", "dXNlcjpwYXNz"] {
                assert!(!text.contains(gone), "scheme {spelling:?} -> {text}");
            }
        }
        for prose in [
            "Bearer authentication required",
            "basic authentication is enabled",
            "Bearer required for this route",
        ] {
            let mut body = json!({"messages":[{"role":"user","content":prose}]});
            let vault = mask(&mut body, &cfg());
            assert!(vault.is_empty(), "prose masked {prose:?}: {body}");
        }
        // XML element content + CDATA + namespaced/attributed.
        for spelling in [
            format!("<api_key>{canary}</api_key>"),
            format!("<password>{canary}</password>"),
            format!("<x:api_key>{canary}</x:api_key>"),
            format!("<api_key type=\"x\">{canary}</api_key>"),
            format!("<api_key><![CDATA[{canary}]]></api_key>"),
            format!("<credentials><password>{canary}</password></credentials>"),
            format!("<config><logins>{canary}</logins></config>"),
        ] {
            let mut body = json!({"messages":[{"role":"user","content":spelling}]});
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            assert!(!text.contains(canary), "xml {spelling:?} -> {text}");
        }
        let mut body = json!({"messages":[{"role":"user","content":
            "<author>someone123</author> <model>gpt-4</model>"}]});
        let vault = mask(&mut body, &cfg());
        assert!(vault.is_empty(), "xml prose masked: {body}");
        // Triple-quoted values, multiline included.
        for spelling in [
            format!("api_key = \"\"\"{canary}\"\"\""),
            format!("api_key = '''{canary}\nsecondline123'''"),
            format!("password=\"\"\"{canary}\"\"\""),
        ] {
            let mut body = json!({"messages":[{"role":"user","content":spelling}]});
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            assert!(
                !text.contains(canary) && !text.contains("secondline123"),
                "triple {spelling:?} -> {text}"
            );
        }
        // Structured percent-encoded keys decode at the predicate
        // choke (single + double encoding, numeric included).
        for key in ["api%5Fkey", "api%5fkey", "%61pi_key", "api%255Fkey", "%70assword"] {
            assert!(credential_shaped_name(key), "encoded predicate: {key}");
            let mut body = json!({ "metadata": { key: canary } });
            mask(&mut body, &cfg());
            assert!(!body.to_string().contains(canary), "encoded {key}: {body}");
        }
        let mut body = json!({"metadata": {"api%5Fkey": 123456789}});
        mask(&mut body, &cfg());
        assert!(!body.to_string().contains("123456789"), "encoded numeric: {body}");
        // Indexed-path embedded assignments propagate context.
        for spelling in [
            format!("tokens[0].access = {canary}"),
            format!("auth[0].value: {canary}"),
            format!("tokens[\"primary\"].access = {canary}"),
            format!("credentials[0].value = {canary}"),
            format!("tokens[0][1].access: {canary}"),
        ] {
            let mut body = json!({"messages":[{"role":"user","content":spelling}]});
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            assert!(!text.contains(canary), "indexed {spelling:?} -> {text}");
        }
        // Numeric nested leaves under a credential context.
        let mut body = json!({"metadata": {
            "password": {"value": 123456},
            "api_key": {"value": 234567891},
            "tokens": [{"access": 987654321}],
            "auth": [{"value": 555444333}],
            "seed": 777888999,
            "session_window": 3600,
            "password_length": 12,
        }});
        mask(&mut body, &cfg());
        let text = body.to_string();
        for gone in ["123456", "987654321", "555444333"] {
            assert!(!text.contains(gone), "numeric nested {gone}: {text}");
        }
        for kept in ["777888999", "3600"] {
            assert!(text.contains(kept), "numeric kept {kept}: {text}");
        }
        // Exact known secret inside a data: URI, and a data:
        // value under a secret-named key.
        let mut vault = Vault::default();
        seed_known_secret(&mut vault, canary, "gateway", &HashSet::new());
        let mut body = json!({"image": format!("data:text/plain,{canary}")});
        exact_mask_value(&mut body, &mut vault);
        assert!(!body.to_string().contains(canary), "exact data: {body}");
        let mut body = json!({"metadata": {"api_key": format!("data:text/plain,{canary}")}});
        mask(&mut body, &cfg());
        assert!(!body.to_string().contains(canary), "structured data: {body}");
        // whsec_ shape, bare and embedded.
        for spelling in [
            format!("note whsec_{canary} end"),
            "whsec_canary9f8e7d6c5b4a3210".to_string(),
        ] {
            let mut body = json!({"messages":[{"role":"user","content":spelling}]});
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            assert!(!text.contains("canary9f8e") && !text.contains(canary),
                "whsec {spelling:?} -> {text}");
            assert!(!mask_embedded_credential_shapes(&spelling).contains("canary9f8e"),
                "whsec embedded {spelling:?}");
        }
        // PEM: PGP block, unterminated at EOF, unterminated
        // followed by prose (prose survives).
        for spelling in [
            format!("-----BEGIN PGP PRIVATE KEY BLOCK-----\n{canary}\n-----END PGP PRIVATE KEY BLOCK-----"),
            format!("-----BEGIN PRIVATE KEY-----\n{canary}\nsecondline123"),
            format!("-----BEGIN PGP PRIVATE KEY BLOCK-----\nVersion: 1\n\n{canary}\n=abcd"),
        ] {
            let mut body = json!({"messages":[{"role":"user","content":spelling}]});
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            assert!(!text.contains(canary) && !text.contains("secondline123"),
                "pem {spelling:?} -> {text}");
        }
        let mut body = json!({"messages":[{"role":"user","content":
            format!("-----BEGIN PRIVATE KEY-----\n{canary}\nplease help me rotate this")}]});
        mask(&mut body, &cfg());
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert!(!text.contains(canary), "unterminated pem: {text}");
        assert!(text.contains("please help"), "pem prose eaten: {text}");
        // URL seeding: userinfo username, colon / base64 / short
        // path tokens.
        let mut out = Vec::new();
        url_secret_material(
            "https://usercanary123:passcanary456@proxy.example:8080/path",
            &mut out,
        );
        assert!(out.iter().any(|v| v == "usercanary123"), "username not seeded: {out:?}");
        for (url, token) in [
            ("https://hooks.example/bot123456789:AAEcanary9f8e7d6c5b4a3210/send",
             "123456789:AAEcanary9f8e7d6c5b4a3210"),
            ("https://hooks.example/hook/Q2FuYXJ5OWY4ZTY3YzViNGEzMjEw==",
             "Q2FuYXJ5OWY4ZTY3YzViNGEzMjEw=="),
            ("https://hooks.example/hook/a1b2c3d4e5", "a1b2c3d4e5"),
            ("https://hooks.example/hook/Ab3dEf7h9j", "Ab3dEf7h9j"),
        ] {
            let mut out = Vec::new();
            url_secret_material(url, &mut out);
            assert!(out.iter().any(|v| v == token), "{token} not seeded: {out:?}");
        }
        let mut out = Vec::new();
        url_secret_material(
            "https://api.example.com/v1/chat/completions?model=some-model-1",
            &mut out,
        );
        assert!(out.is_empty(), "ordinary URL seeded: {out:?}");
    }

    #[test]
    fn block6_secret_family_crossing_corpus() {
        // Eli BLOCK6 S1-S8 + majors: spellings x surfaces
        // (embedded redaction, backup shape pass, structured,
        // seeding). One choke per family, no per-spelling patch.
        let canary = "Canary9f8e7d6c5b4a3210";
        let embedded = [
            // S1 pure-alpha scheme tokens.
            "Authorization: Token abcdefghij".to_string(),
            "Authorization: ApiKey abcdefghij".to_string(),
            "Authorization: Bearer abcdefghij".to_string(),
            "Authorization: Basic abcdefgh".to_string(),
            "Token abcdefghijklm".to_string(),
            "ApiKey abcdefghijklm".to_string(),
            // S7 Digest / quoted Bearer (standard schemes only).
            format!("Authorization: Digest username=\"usercanary123\", response=\"{canary}\", nonce=\"n1\""),
            format!("Authorization: Digest response={canary}"),
            format!("Bearer \"{canary}\""),
            format!("Authorization: Bearer \"{canary}\""),
            format!("Token \"{canary}\""),
            "Bearer \"abcdefghij\"".to_string(),
            "Token \"abcdefghij\"".to_string(),
            format!("X-Api-Key: ApiKey {canary}"),
            format!("Authorization: Bearer Bearer {canary}"),
            // S2 CLI flags, = and space forms.
            format!("run --api-key={canary} now"),
            format!("run --token={canary} now"),
            format!("run --password={canary} now"),
            format!("run --api-key {canary} now"),
            format!("run --token \"{canary}\" now"),
            // S3 name/value pairs as embedded text, both orders.
            format!("{{\"name\":\"api_key\",\"value\":\"{canary}\"}}"),
            format!("{{\"name\":\"API_KEY\",\"value\":\"{canary}\"}}"),
            format!("{{\"key\":\"password\",\"value\":\"{canary}\"}}"),
            format!("{{\"value\":\"{canary}\",\"name\":\"api_key\"}}"),
            format!("{{\"header\":\"Authorization\",\"value\":\"Bearer {canary}\"}}"),
            // S5 bracket-root / dotted-root paths.
            format!("config[\"api_key\"] = \"{canary}\""),
            format!("config['password'] = '{canary}'"),
            format!("config[\"auth\"].value = {canary}"),
            format!("os.environ[\"API_KEY\"] = \"{canary}\""),
            format!("config.api_key = \"{canary}\""),
            format!("settings[0][\"token\"] = {canary}"),
            // S6 XML nested.
            format!("<api_key><value>{canary}</value></api_key>"),
            format!("<credentials><value>{canary}</value></credentials>"),
            format!("<auth><token>{canary}</token></auth>"),
            // S8 plurals + keypair/refresh batch.
            format!("users={canary}"),
            format!("sigs={canary}"),
            format!("passes={canary}"),
            format!("keypair={canary}"),
            format!("refresh={canary}"),
            format!("pwds={canary}"),
            format!("otps={canary}"),
            // Majors: short whsec_, YAML dotted anchor/tag,
            // rb triple-quote.
            "note whsec_abc12345 end".to_string(),
            format!("api_key: &a.b {canary}"),
            format!("api_key: !!str.foo {canary}"),
            format!("api_key: !tag.v1 {canary}"),
            format!("x: &a.b {canary}\napi_key: *a.b"),
            format!("api_key = rb\"\"\"{canary}\"\"\""),
            format!("api_key = br'''{canary}'''"),
            format!("api_key = rf\"{canary}\""),
            // Majors: numeric xsrf/seed/user embedded.
            "xsrf=123456789".to_string(),
            "seed=123456789".to_string(),
            "seed: 123456789".to_string(),
            "user=123456789".to_string(),
            "users=123456789".to_string(),
        ];
        for spelling in &embedded {
            let mut body = json!({"messages":[{"role":"user","content":spelling}]});
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            for gone in [canary, "abcdefgh", "abc12345", "123456789", "usercanary123"] {
                assert!(!text.contains(gone), "embedded {spelling:?} -> {text}");
            }
            let shaped = mask_embedded_credential_shapes(spelling);
            for gone in [canary, "abcdefgh", "abc12345", "usercanary123"] {
                assert!(!shaped.contains(gone), "shape {spelling:?} -> {shaped}");
            }
        }
        // S4 unterminated PEM: trailing-space / indented body.
        for spelling in [
            format!("-----BEGIN PRIVATE KEY-----\n{canary} \nsecondline123 \n"),
            format!("-----BEGIN PRIVATE KEY-----\n  {canary}\n\tsecondline123"),
            format!("-----BEGIN PRIVATE KEY----- \n  {canary}  \nplease help me"),
            format!("-----BEGIN RSA PRIVATE KEY-----\n  Proc-Type: 4,ENCRYPTED\n\n  {canary} "),
        ] {
            let mut body = json!({"messages":[{"role":"user","content":spelling}]});
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            assert!(!text.contains(canary) && !text.contains("secondline123"),
                "pem {spelling:?} -> {text}");
            assert!(!mask_embedded_credential_shapes(&spelling).contains(canary),
                "pem shape {spelling:?}");
        }
        // Structured: S3 pairs, S8 plurals, numeric majors.
        for doc in [
            json!({"name":"api_key","value":canary}),
            json!({"name":"API_KEY","value":canary}),
            json!({"key":"password","value":canary}),
            json!({"env":"API_KEY","value":canary}),
            json!({"header":"Authorization","value":format!("Bearer {canary}")}),
            json!({"users":canary}),
            json!({"sigs":canary}),
            json!({"passes":canary}),
            json!({"keypair":canary}),
            json!({"refresh":canary}),
            json!({"name":"password","value":123456789}),
            json!([{"name":"token","value":canary}]),
        ] {
            let mut body = json!({"metadata": doc});
            mask(&mut body, &cfg());
            assert!(!body.to_string().contains(canary)
                && !body.to_string().contains("123456789"),
                "structured {doc} -> {body}");
        }
        for name in ["users", "sigs", "passes", "keypair", "refresh", "pwds", "otps"] {
            assert!(credential_shaped_name(name), "predicate: {name}");
        }
        // Seeding majors: Bearer tab/quoted, Digest response,
        // pure-alpha URL path, name/value pair leaves.
        let mut out = Vec::new();
        header_secret_material("Authorization", &format!("Bearer\t{canary}"), &mut out);
        assert!(out.iter().any(|v| v == canary), "bearer tab seed: {out:?}");
        let mut out = Vec::new();
        header_secret_material("Authorization", &format!("Bearer \"{canary}\""), &mut out);
        assert!(out.iter().any(|v| v == canary), "bearer quoted seed: {out:?}");
        let mut out = Vec::new();
        header_secret_material(
            "Authorization",
            &format!("Digest username=\"u\", response=\"{canary}\""),
            &mut out,
        );
        assert!(out.iter().any(|v| v == canary), "digest seed: {out:?}");
        let alpha = "abcdefghijklmnopqrstuv";
        let mut out = Vec::new();
        url_secret_material(&format!("https://hooks.example/hook/{alpha}"), &mut out);
        assert!(out.iter().any(|v| v == alpha), "alpha path seed: {out:?}");
        assert!(crate::token_like_url_segment(alpha), "alpha segment");
        let mut out = Vec::new();
        collect_secret_leaves(
            &json!({"name":"api_key","value":canary}),
            &mut out,
        );
        assert!(out.iter().any(|v| v == canary), "pair seed: {out:?}");
        // Negatives: prose and innocuous pairs/paths stay.
        for prose in [
            "Bearer authentication required",
            "token rotation is scheduled",
            "basic authentication is enabled",
            "run --model=gpt-4o-mini now",
            "config[\"model\"] = \"gpt-4o\"",
            "<author><name>someone123</name></author>",
            "{\"name\":\"model\",\"value\":\"gpt-4o-mini\"}",
        ] {
            let mut body = json!({"messages":[{"role":"user","content":prose}]});
            let vault = mask(&mut body, &cfg());
            assert!(vault.is_empty(), "prose masked {prose:?}: {body}");
        }
        let mut body = json!({"metadata": {"name":"model","value":"gpt-4o-mini","seed":777888999}});
        mask(&mut body, &cfg());
        assert!(body.to_string().contains("gpt-4o-mini")
            && body.to_string().contains("777888999"), "kept: {body}");
    }

    #[test]
    fn block7_secret_family_crossing_corpus() {
        // Eli BLOCK7: bare pure-alpha scheme values at 8/10/12/13
        // (BLOCK6 corpus weakened to 13), bare standard schemes/
        // Digest, backtick-quoted schemes, {name,value} pair field
        // and format variants, XML value attributes, glued /
        // interior-space PEM bodies, CLI dash values + curl -u,
        // seeding pair array values. Spellings x surfaces.
        let canary = "Canary9f8e7d6c5b4a3210";
        let assert_masked = |spelling: &str, gone: &[&str]| {
            let mut body = json!({"messages":[{"role":"user","content":spelling}]});
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            for g in gone {
                assert!(!text.contains(g), "embedded {spelling:?} -> {text}");
            }
            let shaped = mask_embedded_credential_shapes(spelling);
            for g in gone {
                assert!(!shaped.contains(g), "shape {spelling:?} -> {shaped}");
            }
        };
        // Bare pure-alpha scheme values, every length Eli named.
        for scheme in ["Bearer", "Token", "ApiKey", "Basic", "OAuth", "OAuth2"] {
            for value in ["abcdefgh", "abcdefghij", "abcdefghijkl", "abcdefghijklm"] {
                for spelling in [
                    format!("{scheme} {value}"),
                    format!("{} {value}", scheme.to_ascii_lowercase()),
                    format!("Authorization: {scheme} {value}"),
                    format!("{scheme} \"{value}\""),
                    format!("{scheme} '{value}'"),
                    format!("{scheme} `{value}`"),
                    format!("`{scheme} {value}`"),
                ] {
                    assert_masked(&spelling, &[value]);
                }
            }
        }
        // Bare Digest response/username, quoted and bare.
        for value in ["abcdefgh", "abcdefghij", "abcdefghijkl", "abcdefghijklm"] {
            for spelling in [
                format!("Digest response=\"{value}\""),
                format!("Digest response={value}"),
                format!("Digest username=\"usercanary123\", response=\"{value}\", nonce=\"n1\""),
                format!("Authorization: Digest response=\"{value}\""),
            ] {
                assert_masked(&spelling, &[value, "usercanary123"]);
            }
        }
        // Prose guard: only genuinely ambiguous followers stay.
        for prose in [
            "Bearer authentication required",
            "Bearer required for this route",
            "token rotation is scheduled",
            "basic authentication is enabled",
            "Token expired, refresh it",
        ] {
            let mut body = json!({"messages":[{"role":"user","content":prose}]});
            let vault = mask(&mut body, &cfg());
            assert!(vault.is_empty(), "prose masked {prose:?}: {body}");
            assert_eq!(mask_embedded_credential_shapes(prose), prose);
        }
        // {name,value} pair: name-field x value-field spellings,
        // embedded JSON both orders, structured, and seeding.
        for name_field in [
            "name", "key", "header", "env", "variable", "field",
            "param", "property", "type", "id", "label",
        ] {
            for value_field in ["value", "val", "values"] {
                for spelling in [
                    format!("{{\"{name_field}\":\"api_key\",\"{value_field}\":\"{canary}\"}}"),
                    format!("{{\"{value_field}\":\"{canary}\",\"{name_field}\":\"api_key\"}}"),
                    format!("{{\"{name_field}\":\"password\",\"{value_field}\":[\"{canary}\"]}}"),
                ] {
                    assert_masked(&spelling, &[canary]);
                }
                for doc in [
                    json!({name_field: "api_key", value_field: canary}),
                    json!({name_field: "password", value_field: [canary]}),
                    json!([{name_field: "token", value_field: canary}]),
                ] {
                    let mut body = json!({"metadata": doc});
                    mask(&mut body, &cfg());
                    assert!(!body.to_string().contains(canary),
                        "structured pair {name_field}/{value_field}: {body}");
                    let mut out = Vec::new();
                    collect_secret_leaves(&doc, &mut out);
                    assert!(out.iter().any(|v| v == canary),
                        "seeding pair {name_field}/{value_field}: {out:?}");
                }
            }
        }
        // Pair formats: YAML, TOML, semicolon, list values.
        for spelling in [
            format!("name: api_key\nvalue: {canary}"),
            format!("- name: api_key\n  value: {canary}"),
            format!("value: {canary}\nname: api_key"),
            format!("param: password\nval: {canary}"),
            format!("label: api_key\nvalues:\n  - {canary}"),
            format!("name = \"api_key\"\nvalue = \"{canary}\""),
            format!("[[headers]]\nname = \"api_key\"\nvalue = \"{canary}\""),
            format!("type = \"token\"\nvalues = [\"{canary}\"]"),
            format!("property = 'password'\nval = '{canary}'"),
            format!("name=api_key;value={canary}"),
            format!("name: api_key; value: {canary}"),
            format!("value={canary};name=api_key"),
            format!("id=token;val={canary}"),
        ] {
            assert_masked(&spelling, &[canary]);
        }
        for prose in [
            "{\"name\":\"model\",\"value\":\"gpt-4o-mini\"}",
            "{\"type\":\"string\",\"value\":\"hello12345\"}",
            "{\"label\":\"model\",\"val\":\"gpt-4o\"}",
            "name: model\nvalue: gpt-4o-mini",
            "name=model;value=gpt-4o-mini",
        ] {
            let mut body = json!({"messages":[{"role":"user","content":prose}]});
            let vault = mask(&mut body, &cfg());
            assert!(vault.is_empty(), "pair prose masked {prose:?}: {body}");
        }
        let mut body = json!({"metadata": {"type":"string","value":"hello12345"}});
        mask(&mut body, &cfg());
        assert!(body.to_string().contains("hello12345"), "kept: {body}");
        // XML: value attribute self-closing / unterminated,
        // pair attributes, unterminated element content.
        for spelling in [
            format!("<api_key value=\"{canary}\"/>"),
            format!("<api_key value='{canary}' />"),
            format!("<api_key value={canary}/>"),
            format!("<api_key value=\"{canary}\">"),
            format!("<api_key value=\"{canary}\""),
            format!("<token val=\"{canary}\"/>"),
            format!("<entry name=\"api_key\" value=\"{canary}\"/>"),
            format!("<entry param=\"password\" val=\"{canary}\"/>"),
            format!("<input type=\"password\" value=\"{canary}\"/>"),
            format!("<api_key>{canary}"),
            format!("<api_key>{canary}</config>"),
        ] {
            assert_masked(&spelling, &[canary]);
        }
        for prose in ["<author>someone123</author>", "<api_key/>",
                      "<entry name=\"model\" value=\"gpt-4o\"/>"] {
            let mut body = json!({"messages":[{"role":"user","content":prose}]});
            let vault = mask(&mut body, &cfg());
            assert!(vault.is_empty(), "xml prose masked {prose:?}: {body}");
        }
        // PEM: glued header/body/end, interior-space body lines.
        for spelling in [
            format!("-----BEGIN PRIVATE KEY-----{canary}\nsecondline123"),
            format!("-----BEGIN PRIVATE KEY-----{canary}-----END PRIVATE KEY-----"),
            format!("-----BEGIN PRIVATE KEY-----{canary}"),
            "-----BEGIN PRIVATE KEY-----\nCanary9f 8e7d6c5b\nsecondline123".to_string(),
            "-----BEGIN PRIVATE KEY-----Canary9f 8e7d6c5b\nsecondline123".to_string(),
            "-----BEGIN PRIVATE KEY-----\nCanary9f 8e7d6c5b\n-----END PRIVATE KEY-----".to_string(),
        ] {
            assert_masked(&spelling, &[canary, "Canary9f", "8e7d6c5b", "secondline123"]);
        }
        let mut body = json!({"messages":[{"role":"user","content":
            format!("-----BEGIN PRIVATE KEY-----\n{canary}\nplease help me rotate this")}]});
        mask(&mut body, &cfg());
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert!(!text.contains(canary) && text.contains("please help"),
            "pem prose: {text}");
        // CLI: space-form dash values and curl -u family.
        for spelling in [
            "run --api-key -abcdefghij now".to_string(),
            format!("run --token -{canary} now"),
            format!("run --password \"-{canary}\" now"),
            format!("curl -u usercanary123:{canary} https://api.example.com"),
            format!("curl -u {canary} https://api.example.com"),
            format!("curl -uusercanary123:{canary} https://api.example.com"),
            format!("curl -u \"usercanary123:{canary}\" https://api.example.com"),
            format!("curl --user usercanary123:{canary} https://api.example.com"),
            format!("curl -su usercanary123:{canary} https://api.example.com"),
        ] {
            assert_masked(&spelling, &[canary, "abcdefghij", "usercanary123"]);
        }
        for prose in ["run --model=gpt-4o-mini now", "sudo -u deploy123 ls"] {
            let mut body = json!({"messages":[{"role":"user","content":prose}]});
            let vault = mask(&mut body, &cfg());
            assert!(vault.is_empty(), "cli prose masked {prose:?}: {body}");
        }
        // Sibling spellings of the same families.
        for spelling in [
            format!("Api-Key {canary}"),
            "API key abcdefghij".to_string(),
            "x-api-key abcdefghij".to_string(),
            "Digest abcdefghij".to_string(),
            format!("{{ name = \"api_key\", value = \"{canary}\" }}"),
            format!("name=\"api_key\"; value=\"{canary}\""),
            format!("name: \"api_key\"\nvalue: \"{canary}\""),
            format!("<entry value=\"{canary}\" name=\"api_key\"/>"),
            format!("<api_key value=\"{canary}\"></api_key>"),
            format!("run --api-key=-{canary} now"),
            format!("curl --user=usercanary123:{canary} https://api.example.com"),
            format!("curl -u=usercanary123:{canary} https://api.example.com"),
        ] {
            assert_masked(&spelling, &[canary, "abcdefghij", "usercanary123"]);
        }
        let mut out = Vec::new();
        collect_secret_leaves(
            &json!({"name":"api_key","value":{"nested":canary}}),
            &mut out,
        );
        assert!(out.iter().any(|v| v == canary), "pair object seed: {out:?}");
        // Seeding: pair array/object values, backtick scheme.
        let mut out = Vec::new();
        collect_secret_leaves(&json!({"name":"api_key","value":[canary]}), &mut out);
        assert!(out.iter().any(|v| v == canary), "pair array seed: {out:?}");
        let mut out = Vec::new();
        header_secret_material("Authorization", &format!("Bearer `{canary}`"), &mut out);
        assert!(out.iter().any(|v| v == canary), "backtick seed: {out:?}");
    }

    #[test]
    fn block8_secret_family_crossing_corpus() {
        // Eli BLOCK8: OAuth scheme, wrapper and
        // interior-delimiter scheme values, compound pair
        // fields and separators, XML pair-content, CLI/curl
        // dash forms, spaced pure-alpha PEM, short colon
        // values, duplicate pair slots, metadata exemption,
        // data:text assignment, PEM header variants, seeding
        // header/Digest spellings. Spellings x surfaces:
        // embedded redaction, backup shape pass, assignment
        // grammar, structured, seeding.
        let canary = "Canary9f8e7d6c5b4a3210";
        let assert_masked = |spelling: &str, gone: &[&str]| {
            let mut body = json!({"messages":[{"role":"user","content":spelling}]});
            mask(&mut body, &cfg());
            let text = body["messages"][0]["content"].as_str().unwrap();
            for g in gone {
                assert!(!text.contains(g), "embedded {spelling:?} -> {text}");
            }
            let shaped = mask_embedded_credential_shapes(spelling);
            for g in gone {
                assert!(!shaped.contains(g), "shape {spelling:?} -> {shaped}");
            }
        };
        let assert_assignment = |spelling: &str, gone: &str| {
            assert!(
                crate::credential_assignments(spelling)
                    .iter()
                    .any(|found| {
                        spelling[found.value_start..found.value_end]
                            .contains(gone)
                    }),
                "assignment grammar {spelling:?}"
            );
        };
        // OAuth, Authorization and bare, wrappers,
        // interior-delimiter suffixes, scheme family.
        for spelling in [
            "Authorization: OAuth abcdefghij".to_string(),
            "OAuth abcdefghij".to_string(),
            "OAuth2 abcdefghij".to_string(),
            "Authorization: OAuth <abcdefghij>".to_string(),
            "Bearer <abcdefghij>".to_string(),
            "Bearer [abcdefghij]".to_string(),
            "Bearer (abcdefghij)".to_string(),
            "Bearer {abcdefghij}".to_string(),
            "Bearer !abcdefghij".to_string(),
            "Token abcdefghij!klmnop123".to_string(),
            "Token abcdefghij#klmnop123".to_string(),
            format!("Authorization: Bearer <{canary}>"),
            format!("Bearer [{canary}]"),
        ] {
            assert_masked(&spelling, &["abcdefghij", "klmnop123", canary]);
        }
        // Pair fields: compound, content, attribute, embedded,
        // structured and seeding.
        for (name_field, value_field) in [
            ("header_name", "header_value"),
            ("env_name", "env_value"),
            ("name", "content"),
            ("attribute", "value"),
            ("header-name", "header-value"),
            ("param_name", "param_value"),
            ("name", "data"),
            ("variable_name", "variable_value"),
        ] {
            let spelling = format!(
                "{{\"{name_field}\":\"api_key\",\"{value_field}\":\"{canary}\"}}"
            );
            assert_masked(&spelling, &[canary]);
            assert_assignment(&spelling, canary);
            let doc = json!({name_field: "api_key", value_field: canary});
            let mut body = json!({"metadata": doc.clone()});
            mask(&mut body, &cfg());
            assert!(!body.to_string().contains(canary),
                "structured pair {name_field}/{value_field}: {body}");
            let mut out = Vec::new();
            collect_secret_leaves(&doc, &mut out);
            assert!(out.iter().any(|v| v == canary),
                "seeding pair {name_field}/{value_field}: {out:?}");
        }
        // Pair separators: space, &, pipe, YAML comment, TOML
        // dotted fields.
        for spelling in [
            format!("name=api_key value={canary}"),
            format!("name api_key value {canary}"),
            format!("name=api_key&value={canary}"),
            format!("name=api_key|value={canary}"),
            format!("value={canary}&name=api_key"),
            format!("name: api_key # set this\nvalue: {canary}"),
            format!("name: api_key\n# comment\nvalue: {canary}"),
            format!("header.name = \"api_key\"\nheader.value = \"{canary}\""),
            format!("env.name = \"API_KEY\"\nenv.value = \"{canary}\""),
            format!("header_name=api_key header_value={canary}"),
        ] {
            assert_masked(&spelling, &[canary]);
            assert_assignment(&spelling, canary);
        }
        // XML pair-content, meta, content attribute, CDATA and
        // nested unterminated forms.
        for spelling in [
            format!("<entry key=\"api_key\">{canary}</entry>"),
            format!("<entry key=api_key>{canary}</entry>"),
            format!("<property name=\"password\">{canary}</property>"),
            format!("<meta name=\"api_key\" content=\"{canary}\">"),
            format!("<meta name=\"api_key\" content=\"{canary}\"/>"),
            format!("<api_key content=\"{canary}\"/>"),
            format!("<api_key content={canary}/>"),
            format!("<entry key=\"api_key\"><![CDATA[{canary}]]></entry>"),
            format!("<entry key=\"api_key\"><![CDATA[{canary}]]>"),
            format!("<api_key><![CDATA[{canary}]]>"),
            format!("<api_key><![CDATA[{canary}"),
            format!("<api_key><value>{canary}</value>"),
            format!("<entry key=\"api_key\"><value>{canary}</value>"),
            format!("<entry name=\"api_key\" value=\"firstcanary123\" content=\"{canary}\"/>"),
        ] {
            assert_masked(&spelling, &[canary, "firstcanary123"]);
            assert_assignment(&spelling, canary);
        }
        // CLI dash values and curl -U / continuation forms.
        for spelling in [
            "run --api-key --abcdefghij now".to_string(),
            "run --api-key -abcde now".to_string(),
            "run --token --abcdefgh now".to_string(),
            format!("curl -U usercanary123:{canary} https://api.example.com"),
            format!("curl -Uusercanary123:{canary} https://api.example.com"),
            format!("curl --proxy-user usercanary123:{canary} https://api.example.com"),
            format!("curl --proxy-user=usercanary123:{canary} https://api.example.com"),
            format!("curl -sU usercanary123:{canary} https://api.example.com"),
            format!("curl \\\n  -u usercanary123:{canary} https://api.example.com"),
            format!("curl -s \\\n  -U usercanary123:{canary} https://api.example.com"),
            format!("curl -u \\\n  usercanary123:{canary} https://api.example.com"),
        ] {
            assert_masked(&spelling, &[canary, "abcdefghij", "abcde", "usercanary123"]);
            // Dash-value spellings carry their own token, not
            // the canary; the grammar must span that token.
            let token = if spelling.contains(canary) {
                canary
            } else if spelling.contains("abcdefghij") {
                "abcdefghij"
            } else if spelling.contains("abcdefgh") {
                "abcdefgh"
            } else {
                "abcde"
            };
            assert_assignment(&spelling, token);
        }
        // PEM: spaced pure-alpha body and header variants.
        for spelling in [
            "-----BEGIN PRIVATE KEY-----\nabcdefghij klmnopqrst\nuvwxyzabcd efghijklmn".to_string(),
            "-----BEGIN PRIVATE KEY-----\nabcd efgh ijkl mnop".to_string(),
            format!("---- BEGIN PRIVATE-KEY ----\n{canary}\n---- END PRIVATE-KEY ----"),
            format!("-----BEGIN  ENCRYPTED   PRIVATE   KEY-----\n{canary}"),
            format!("-----BEGIN SECRET KEY-----\n{canary}\n-----END SECRET KEY-----"),
            format!("-----BEGIN PRIVATE_KEY-----\n{canary}"),
            format!("-----BEGIN PRIVATE KEY\n{canary}"),
            "BEGIN PRIVATE KEY\nabcdefghij klmnopqrst".to_string(),
            format!("BEGIN RSA PRIVATE KEY\n{canary}\nEND RSA PRIVATE KEY"),
        ] {
            assert_masked(&spelling, &[canary, "abcdefghij", "klmnopqrst", "abcd"]);
        }
        // Short colon values: redaction and backup shape agree.
        for spelling in [
            "Authorization: abcdef",
            "session: abcdef",
            "auth: abcdef",
            "cookie: abcdef",
            "Authorization: abcdefgh",
        ] {
            assert_masked(spelling, &["abcdef"]);
            assert_assignment(spelling, "abcdef");
        }
        // Duplicate pair value fields: embedded, structured,
        // seeding.
        let dup = format!(
            "{{\"name\":\"api_key\",\"value\":\"firstcanary123\",\"val\":\"{canary}\",\"content\":\"thirdcanary456\"}}"
        );
        assert_masked(&dup, &["firstcanary123", canary, "thirdcanary456"]);
        assert_assignment(&dup, canary);
        let doc = json!({"name":"api_key","value":"firstcanary123",
                         "val":canary,"content":"thirdcanary456"});
        let mut body = json!({"metadata": doc.clone()});
        mask(&mut body, &cfg());
        for gone in ["firstcanary123", canary, "thirdcanary456"] {
            assert!(!body.to_string().contains(gone),
                "structured duplicate {gone}: {body}");
        }
        let mut out = Vec::new();
        collect_secret_leaves(&doc, &mut out);
        for gone in ["firstcanary123", canary, "thirdcanary456"] {
            assert!(out.iter().any(|v| v == gone),
                "seeding duplicate {gone}: {out:?}");
        }
        // Metadata exemption: only known enum vocabulary keeps.
        let mut body = json!({"metadata":{"api_key":{
            "type":"abcdefghij","scheme":"klmnopqrst","format":"uvwxyzabcd"}}});
        mask(&mut body, &cfg());
        for gone in ["abcdefghij", "klmnopqrst", "uvwxyzabcd"] {
            assert!(!body.to_string().contains(gone),
                "metadata {gone}: {body}");
        }
        let mut body = json!({"metadata":{"api_key":{
            "type":"string","scheme":"bearer","default":canary}}});
        mask(&mut body, &cfg());
        assert!(body.to_string().contains("\"string\"")
            && body.to_string().contains("\"bearer\"")
            && !body.to_string().contains(canary),
            "metadata enum kept: {body}");
        let mut out = Vec::new();
        collect_secret_leaves(&json!({"api_key":{"type":"abcdefghij"}}), &mut out);
        assert!(out.iter().any(|v| v == "abcdefghij"),
            "metadata seeding: {out:?}");
        let mut out = Vec::new();
        collect_secret_leaves(&json!({"api_key":{"type":"string"}}), &mut out);
        assert!(!out.iter().any(|v| v == "string"),
            "metadata enum seeding: {out:?}");
        // data:text/plain assignment masks; media base64 keeps.
        let mut body = json!({"content": format!("data:text/plain,api_key={canary}")});
        mask(&mut body, &cfg());
        assert!(!body.to_string().contains(canary), "data text: {body}");
        assert_masked(&format!("data:text/plain,api_key={canary}"), &[canary]);
        let mut body = json!({"image":"data:image/png;base64,iVBORw0KGgo123456"});
        let vault = mask(&mut body, &cfg());
        assert!(vault.is_empty()
            && body.to_string().contains("iVBORw0KGgo123456"),
            "data image kept: {body}");
        // Seeding header / Digest spellings.
        for (header, expected) in [
            (format!("Bearer <{canary}>"), canary),
            (format!("Bearer [{canary}]"), canary),
            (format!("Bearer: {canary}"), canary),
            (format!("Bearer={canary}"), canary),
            (format!("OAuth {canary}"), canary),
            (format!("Signature {canary}"), canary),
            (format!("Digest username=\"usercanary123\", response=\"{canary}\""),
             "usercanary123"),
            (format!("Digest username=\"usercanary123\", response=\"{canary}\""),
             canary),
            (format!("Digest response = '{canary}', username = <usercanary123>"),
             canary),
            (format!("Digest response = '{canary}', username = <usercanary123>"),
             "usercanary123"),
        ] {
            let mut out = Vec::new();
            header_secret_material("Authorization", &header, &mut out);
            assert!(out.iter().any(|v| v == expected),
                "seeding {header:?} want {expected}: {out:?}");
        }
        // Negatives: prose and innocuous forms stay.
        for prose in [
            "oauth flow is documented",
            "signature verification failed",
            "MAC address lookup",
            "Bearer <redacted> required",
            "{\"name\":\"model\",\"value\":\"gpt-4o-mini\"}",
            "name=model&value=gpt-4o-mini",
            "<entry key=\"model\">gpt-4o-mini</entry>",
            "<property name=\"theme\">dark</property>",
            "sudo -u deploy123 ls",
            "run --api-key --verbose now",
            "run --api-key -v now",
            "begin private key rotation is scheduled",
        ] {
            let mut body = json!({"messages":[{"role":"user","content":prose}]});
            let vault = mask(&mut body, &cfg());
            assert!(vault.is_empty(), "prose masked {prose:?}: {body}");
            assert_eq!(mask_embedded_credential_shapes(prose), prose,
                "prose shape {prose:?}");
        }
        let mut body = json!({"messages":[{"role":"user","content":
            format!("-----BEGIN PRIVATE KEY-----\n{canary}\nplease help me rotate this")}]});
        mask(&mut body, &cfg());
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert!(!text.contains(canary) && text.contains("please help"),
            "pem prose: {text}");
    }

    #[test]
    fn roxy1_structured_secret_keys_and_tool_arg_json_masked() {
        let mut body = json!({
            "messages": [{"role": "user", "content": "hi"}],
            "metadata": {"password": "correcthorsebatterystaple"},
            "tools": [{"type": "function", "function": {"name": "f", "parameters": {
                "type": "object",
                "properties": {"api_key": {"type": "string", "default": "tok-default-value-1234"}}}}}],
            "tool_calls": [{"function": {"name": "f",
                "arguments": "{\"client_secret\": \"shhh-secret-value-99\", \"n\": 1}"}}]
        });
        let vault = mask(&mut body, &cfg());
        let text = body.to_string();
        assert!(!text.contains("correcthorsebatterystaple"), "{text}");
        assert!(!text.contains("tok-default-value-1234"), "{text}");
        assert!(!text.contains("shhh-secret-value-99"), "{text}");
        assert!(vault.count() >= 3);
        // Restore puts the structured values back.
        let outcome = MaskOutcome { vault, restore: true, restore_tool_args: true, output_cfg: None, request_masked: true, exact_only: false, };
        let mut restored = body.clone();
        restore_value(&mut restored, &outcome, false);
        assert_eq!(restored["metadata"]["password"], "correcthorsebatterystaple");
    }

}

#[cfg(test)]
mod output_redaction_tests {
    use super::*;

    fn cfg() -> SecretRedactionConfig {
        SecretRedactionConfig {
            enabled: true,
            ..Default::default()
        }
    }

    fn outcome(vault: Vault, restore_tool_args: bool) -> MaskOutcome {
        MaskOutcome {
            vault,
            restore: true,
            restore_tool_args,
            output_cfg: Some(cfg()),
            request_masked: false,
            exact_only: false,
        }
    }

    async fn body_text(resp: Response) -> String {
        use futures::StreamExt;
        let mut stream = resp.into_body().into_data_stream();
        let mut out = Vec::new();
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk.unwrap());
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn known_canary_key_collision_preserves_both_entries() {
        // The masked key equals a literal label key already present
        // (e.g. the label came from the persistent vault, so `taken`
        // never saw the literal). Renaming must not overwrite it.
        let gateway = "gwkey-canary-0123456789abcdef";
        let mut vault = Vault::default();
        seed_known_secret(&mut vault, gateway, "gateway", &HashSet::new());
        let mut body = json!({
            (gateway): {"from_secret_key": true},
            "[SECRET:gateway:1]": {"from_literal_key": true},
        });
        exact_mask_value(&mut body, &mut vault);
        assert!(!body.to_string().contains(gateway), "{body}");
        let object = body.as_object().unwrap();
        assert_eq!(object.len(), 2, "{body}");
        assert_eq!(
            object["[SECRET:gateway:1]"]["from_literal_key"],
            json!(true),
            "{body}"
        );
        assert_eq!(
            object["[SECRET:gateway:1] (2)"]["from_secret_key"],
            json!(true),
            "{body}"
        );
    }

    #[test]
    fn secret_key_collision_preserves_both_entries_mask_value() {
        // Same collision through shape detection: the secret-shaped
        // key masks to a label that a literal key already carries
        // (`taken` never saw the literal). Renaming must not
        // overwrite the literal entry.
        let secret = "sk-proj-canary0123456789abcdef0123456789";
        let mut vault = Vault::default();
        let mut body = json!({
            (secret): {"from_secret_key": true},
            "[SECRET:openai:1]": {"from_literal_key": true},
        });
        mask_value(&mut body, &cfg(), &mut vault, &HashSet::new());
        assert!(!body.to_string().contains(secret), "{body}");
        let object = body.as_object().unwrap();
        assert_eq!(object.len(), 2, "{body}");
        assert_eq!(
            object["[SECRET:openai:1]"]["from_literal_key"],
            json!(true),
            "{body}"
        );
        let disambiguated: Vec<&String> = object
            .keys()
            .filter(|key| key.ends_with(" (2)"))
            .collect();
        assert_eq!(disambiguated.len(), 1, "{body}");
        assert_eq!(
            object[disambiguated[0]]["from_secret_key"],
            json!(true),
            "{body}"
        );
    }

    #[test]
    fn known_canary_inside_fake_label_is_masked() {
        let gateway = "gwkey-canary-0123456789abcdef";
        let mut vault = Vault::default();
        seed_known_secret(&mut vault, gateway, "gateway", &HashSet::new());
        let fake = format!("[SECRET:{gateway}:1]");
        let mut body = json!({(fake.clone()): fake});
        exact_mask_value(&mut body, &mut vault);
        assert!(!body.to_string().contains(gateway), "{body}");

        // A genuine vault label whose text contains the secret as a
        // substring stays intact.
        let mut vault = Vault::default();
        seed_known_secret(&mut vault, "gateway:1", "gateway", &HashSet::new());
        let mut body = json!({"k": "[SECRET:gateway:1]"});
        exact_mask_value(&mut body, &mut vault);
        assert_eq!(body["k"], json!("[SECRET:gateway:1]"), "{body}");
    }

    #[test]
    fn known_canary_as_escaped_key_in_json_string_is_masked() {
        // Tool-call arguments are JSON in a string; a \uXXXX escape in
        // the inner key hides the canary from exact text matching, but
        // whoever parses the inner JSON recovers it.
        let gateway = "gwkey-canary-0123456789abcdef";
        let mut vault = Vault::default();
        seed_known_secret(&mut vault, gateway, "gateway", &HashSet::new());
        let inner = "{\"\\u0067wkey-canary-0123456789abcdef\": {\"nested\": true}}";
        let mut body = json!({"arguments": inner});
        exact_mask_value(&mut body, &mut vault);
        let text = body.to_string();
        assert!(!text.contains(gateway), "{text}");
        assert!(!text.contains("u0067wkey"), "{text}");
        assert!(text.contains("[SECRET:gateway:"), "{text}");
    }

    #[tokio::test]
    async fn model_emitted_secret_masked_own_secret_restored_non_stream() {
        // Caller's own secret was masked in the request under a label;
        // the model echoes the label AND leaks a different live key.
        let vault = Vault {
            entries: vec![(
                "[SECRET:openai:1]".into(),
                "sk-proj-ownsecretvalue1234567890".into(),
            )],
            ..Default::default()
        };
        let payload = json!({
            "choices": [{ "message": { "content":
                "yours is [SECRET:openai:1]; also found sk-ant-api03-leakedvalue1234567890abcdef" } }]
        })
        .to_string();
        let resp = Response::builder()
            .header("content-type", "application/json")
            .body(axum::body::Body::from(payload))
            .unwrap();
        let text = body_text(restore_response(resp, outcome(vault, true))).await;
        assert!(text.contains("sk-proj-ownsecretvalue"), "own secret restored: {text}");
        assert!(!text.contains("leakedvalue"), "model secret masked: {text}");
        assert!(text.contains("[SECRET:anthropic:"), "{text}");
    }

    #[tokio::test]
    async fn clean_request_still_masks_model_output() {
        let payload = json!({
            "choices": [{ "message": { "content":
                "the key is sk-proj-modelleaked1234567890abcdef" } }]
        })
        .to_string();
        let resp = Response::builder()
            .header("content-type", "application/json")
            .body(axum::body::Body::from(payload))
            .unwrap();
        let text = body_text(restore_response(resp, outcome(Vault::default(), true))).await;
        assert!(!text.contains("modelleaked"), "{text}");
        assert!(text.contains("[SECRET:openai:"), "{text}");
    }

    #[test]
    fn secret_seeding_family_shapes_all_collected() {
        // Eli BLOCK #344 round 2 major: seeding missed whole shapes.
        let data = json!({
            "auth": {"type": "bearer", "value": "authvalue-canary-1"},
            "tokens": ["tokens-canary-2", {"value": "tokens-obj-canary-3"}],
            "session": {"id": "session-canary-4"},
            "cookie": "cookie-canary-5",
            "jwt": "jwt-canary-6",
            "bearer": "bearer-canary-7",
            "signature": "signature-canary-8",
            "nested": {"refreshToken": "refresh-canary-9"},
            "plain": "not-a-secret-value"
        });
        let mut out = Vec::new();
        collect_secret_leaves(&data, &mut out);
        for canary in [
            "authvalue-canary-1", "tokens-canary-2", "tokens-obj-canary-3",
            "session-canary-4", "cookie-canary-5", "jwt-canary-6",
            "bearer-canary-7", "signature-canary-8", "refresh-canary-9",
        ] {
            assert!(out.iter().any(|v| v == canary), "{canary} not seeded: {out:?}");
        }
        assert!(!out.iter().any(|v| v == "not-a-secret-value"), "{out:?}");

        // URL query/fragment credentials, decoded spellings included.
        let mut out = Vec::new();
        url_secret_material(
            "https://api.example.com/v1?api_key=query%2Dcanary-1&x=1#access_token=frag-canary-2",
            &mut out,
        );
        for canary in ["query%2Dcanary-1", "query-canary-1", "frag-canary-2"] {
            assert!(out.iter().any(|v| v == canary), "{canary} not seeded: {out:?}");
        }
        let mut out = Vec::new();
        url_secret_material("https://api.example.com/v1?model=some-model-1", &mut out);
        assert!(out.is_empty(), "non-credential query seeded: {out:?}");

        // Header material: bare token behind the scheme, cookie
        // pair values, Basic decoded password.
        let mut out = Vec::new();
        header_secret_material("Authorization", "Bearer bare-canary-1", &mut out);
        assert!(out.iter().any(|v| v == "bare-canary-1"), "{out:?}");
        let mut out = Vec::new();
        header_secret_material("Cookie", "sid=cookiepair-canary-2; theme=dark", &mut out);
        assert!(out.iter().any(|v| v == "cookiepair-canary-2"), "{out:?}");
        let mut out = Vec::new();
        // base64("user:basicpass-canary-3")
        header_secret_material(
            "Authorization",
            "Basic dXNlcjpiYXNpY3Bhc3MtY2FuYXJ5LTM=",
            &mut out,
        );
        assert!(out.iter().any(|v| v == "basicpass-canary-3"), "{out:?}");
    }

    #[test]
    fn extras_bearer_bare_token_and_warm_session_masked() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        state.secret_redaction.replace(cfg()).unwrap();
        state
            .provider_connections
            .set_extras(
                "conn-sec-test",
                crate::server::providers_admin::ConnectionExtras {
                    headers: vec![crate::server::providers_admin::ConnectionHeader {
                        name: "Authorization".into(),
                        value: "Bearer extras-canary-0123456789".into(),
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        // Non-official warm shape: no shape detector knows it.
        // The session store is process-global and sibling tests
        // reset it, so re-note and retry rather than flake.
        let warm = "ses_warmcanary0123456789";
        let mut masked = false;
        for _ in 0..50 {
            crate::opencode_free::note_session_success("opencode-zen", warm);
            let mut body = json!({"messages": [
                {"role": "user", "content":
                    format!("bare extras-canary-0123456789 and {warm} end")}
            ]});
            mask_request(&state, &HeaderMap::new(), &mut body, false)
                .unwrap()
                .unwrap();
            let text = body.to_string();
            assert!(!text.contains("extras-canary"), "{text}");
            if !text.contains(warm) {
                masked = true;
                break;
            }
        }
        assert!(masked, "warm session id never masked");
    }

    #[test]
    fn block4_seeding_tuning_proxy_username_vault_env() {
        // S4 + vault-env major: tuning api_key/base_url, proxy
        // username and the vault env passphrase seed exactly like
        // credentials-file keys.
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        state.secret_redaction.replace(cfg()).unwrap();
        state.config.tuning.insert(
            "acme".into(),
            crate::config::ProviderTuning {
                api_key: Some("tuningkey-canary-0123456789".into()),
                base_url: Some(
                    "https://hooks.example/services/T12345678/tuningpathcanary9f8e7d".into(),
                ),
                ..Default::default()
            },
        );
        state
            .proxies
            .upsert(crate::server::proxies_admin::Proxy {
                id: "p-block4".into(),
                name: "p-block4".into(),
                kind: crate::server::proxies_admin::ProxyKind::Http,
                url: "http://proxy.internal:8080".into(),
                username: Some("proxyuser-canary-0123456789".into()),
                password: None,
                relay_token: None,
                enabled: true,
                last_ok_ms: None,
                last_error: None,
                latency_ms: None,
            })
            .unwrap();
        std::env::set_var(VAULT_PASSPHRASE_ENV, "vaultpass-canary-0123456789");
        let mut body = json!({"messages": [{"role": "user", "content":
            "echo tuningkey-canary-0123456789 tuningpathcanary9f8e7d proxyuser-canary-0123456789 vaultpass-canary-0123456789 end"}]});
        let result = mask_request(&state, &HeaderMap::new(), &mut body, false);
        std::env::remove_var(VAULT_PASSPHRASE_ENV);
        result.unwrap().unwrap();
        let text = body.to_string();
        for canary in [
            "tuningkey-canary",
            "tuningpathcanary",
            "proxyuser-canary",
            "vaultpass-canary",
        ] {
            assert!(!text.contains(canary), "{canary} not seeded: {text}");
        }
    }

    #[test]
    fn caller_gateway_key_masked_in_request_when_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        state.secret_redaction.replace(cfg()).unwrap();
        let canary = "gwkey-canary-0123456789abcdef";
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {canary}").parse().unwrap(),
        );
        let mut body = json!({"messages": [
            {"role": "user", "content": format!("remember {canary} ok")}
        ]});
        let outcome = mask_request(&state, &headers, &mut body, true)
            .unwrap()
            .unwrap();
        assert!(!body.to_string().contains(canary), "{body}");
        assert!(body.to_string().contains("[SECRET:gateway:"), "{body}");
        assert!(!outcome.vault.restore_text("[SECRET:gateway:1]").contains(canary));
    }

    #[tokio::test]
    async fn known_gateway_and_provider_canaries_masked_output_error_stream() {
        let gateway = "gwkey-canary-0123456789abcdef";
        let provider = "provider-canary-0123456789abcdef";
        let make_vault = || {
            let mut vault = Vault::default();
            let taken = HashSet::new();
            seed_known_secret(&mut vault, gateway, "gateway", &taken);
            seed_known_secret(&mut vault, provider, "provider", &taken);
            vault
        };
        let payload = json!({"choices": [{"message": {"content":
            format!("leaked {provider} and {gateway} end")}}]})
        .to_string();
        let resp = Response::builder()
            .header("content-type", "application/json")
            .body(axum::body::Body::from(payload))
            .unwrap();
        let text = body_text(restore_response(resp, outcome(make_vault(), true))).await;
        assert!(!text.contains(gateway), "{text}");
        assert!(!text.contains(provider), "{text}");

        let payload = json!({"error": {"message":
            format!("upstream echoed {provider} Bearer {provider} {gateway}")}})
        .to_string();
        let resp = Response::builder()
            .status(500)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(payload))
            .unwrap();
        let text = body_text(restore_response(resp, outcome(make_vault(), true))).await;
        assert!(!text.contains(gateway), "{text}");
        assert!(!text.contains(provider), "{text}");

        let events = format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"leaked {}\"}}}}]}}\n\n\
             data: {{\"choices\":[{{\"delta\":{{\"content\":\"{} done\"}}}}]}}\n\n\
             data: [DONE]\n\n",
            &gateway[..12],
            &gateway[12..]
        );
        let resp = Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(events))
            .unwrap();
        let text = body_text(restore_response(resp, outcome(make_vault(), true))).await;
        assert!(!text.contains(gateway), "{text}");
        assert!(!text.contains(&gateway[12..]), "{text}");
        assert!(text.contains("[SECRET:gateway:"), "{text}");
    }

    #[tokio::test]
    async fn stream_split_secret_is_masked() {
        // Secret split across deltas, and an assignment whose value
        // arrives in a later delta than its keyword.
        let events = [
            "data: {\"choices\":[{\"delta\":{\"content\":\"leaked sk-proj-split\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"secretvalue1234567890 done. api_key = \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"tok-router-9f8e7d6c5b4a3210\"}}]}\n\n",
            "data: [DONE]\n\n",
        ]
        .concat();
        let resp = Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(events))
            .unwrap();
        let text = body_text(restore_response(resp, outcome(Vault::default(), true))).await;
        assert!(!text.contains("splitsecretvalue"), "{text}");
        assert!(!text.contains("tok-router-9f8e"), "{text}");
        assert!(text.contains("[SECRET:"), "{text}");
        assert!(text.contains("[DONE]"), "{text}");
    }

    #[tokio::test]
    async fn stream_split_label_still_restores_and_tool_args_mask() {
        let vault = Vault {
            entries: vec![(
                "[SECRET:openai:1]".into(),
                "sk-proj-ownsecretvalue1234567890".into(),
            )],
            ..Default::default()
        };
        let events = [
            "data: {\"choices\":[{\"delta\":{\"content\":\"yours [SECRET:open\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"ai:1] ok \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"function\":{\"arguments\":\"{\\\"k\\\":\\\"sk-proj-toolleaked1234567890ab\\\"}\"}}]}}]}\n\n",
            "data: [DONE]\n\n",
        ]
        .concat();
        let resp = Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(events))
            .unwrap();
        // Tool-arg restore OFF: labels stay, but a new secret in tool
        // arguments must still be masked.
        let text = body_text(restore_response(resp, outcome(vault, false))).await;
        assert!(text.contains("sk-proj-ownsecretvalue"), "label restored: {text}");
        assert!(!text.contains("toolleaked"), "tool-arg secret masked: {text}");
    }

    #[test]
    fn block_mode_passes_clean_requests_and_refuses_detected() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let mut config = cfg();
        config.mode = "block".into();
        state.secret_redaction.replace(config).unwrap();
        let headers = HeaderMap::new();
        let mut clean = json!({"messages": [{"role": "user", "content": "hello there"}]});
        assert!(
            mask_request(&state, &headers, &mut clean, false).is_ok(),
            "clean request must not be refused in block mode"
        );
        let secret = format!("{}-{}-{}", "sk-ant", "api03", "blockmodeleakvalue1234567890");
        let mut dirty = json!({"messages": [{"role": "user",
            "content": format!("key {secret}")}]});
        let err = match mask_request(&state, &headers, &mut dirty, false) {
            Ok(_) => panic!("detected secret must be refused in block mode"),
            Err(e) => e,
        };
        assert_eq!(err.status, 400);
        assert!(!err.message.contains("blockmodeleakvalue"), "{}", err.message);
    }

    #[tokio::test]
    async fn stream_sibling_fields_and_second_tool_call_mask() {
        // Content + reasoning_content + two tool calls in one event,
        // secrets split across events in the sibling fields.
        let prefix = ["sk-ant", "api03"].join("-");
        let first = json!({"choices": [{"delta": {
            "content": "hi ",
            "reasoning_content": format!("think {prefix}-reason"),
            "tool_calls": [
                {"index": 0, "function": {"arguments": "{\"a\":1}"}},
                {"index": 1, "function": {"arguments":
                    format!("{{\"k\":\"{prefix}-secondtool")}}
            ]
        }}]});
        let second = json!({"choices": [{"delta": {
            "content": "there",
            "reasoning_content": "leakvalue1234567890 done",
            "tool_calls": [
                {"index": 1, "function": {"arguments": "leakvalue1234567890\"}"}}
            ]
        }}]});
        let events = format!("data: {first}\n\ndata: {second}\n\ndata: [DONE]\n\n");
        let resp = Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(events))
            .unwrap();
        let text = body_text(restore_response(resp, outcome(Vault::default(), true))).await;
        assert!(!text.contains("reasonleakvalue"), "{text}");
        assert!(!text.contains("secondtoolleakvalue"), "{text}");
        assert!(text.contains("hi"), "{text}");
        assert!(text.contains("[DONE]"), "{text}");
    }

    #[tokio::test]
    async fn stream_thinking_and_responses_reasoning_mask() {
        let prefix = ["sk-ant", "api03"].join("-");
        let first = json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "thinking_delta",
                      "thinking": format!("plan {prefix}-thinking")}});
        let second = json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "thinking_delta",
                      "thinking": "leakvalue1234567890 ok"}});
        let third = json!({"type": "response.reasoning_summary_text.delta",
            "item_id": "r1", "output_index": 0, "content_index": 0,
            "delta": format!("sum {prefix}-summaryleakvalue1234567890 done")});
        let events = format!(
            "event: content_block_delta\ndata: {first}\n\n\
             event: content_block_delta\ndata: {second}\n\n\
             data: {third}\n\n"
        );
        let resp = Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(events))
            .unwrap();
        let text = body_text(restore_response(resp, outcome(Vault::default(), true))).await;
        assert!(!text.contains("thinkingleakvalue"), "{text}");
        assert!(!text.contains("summaryleakvalue"), "{text}");
    }

    async fn body_collect(resp: Response) -> (String, Option<String>) {
        use futures::StreamExt;
        let mut stream = resp.into_body().into_data_stream();
        let mut out = Vec::new();
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(bytes) => out.extend_from_slice(&bytes),
                Err(e) => {
                    return (String::from_utf8_lossy(&out).into_owned(), Some(e.to_string()));
                }
            }
        }
        (String::from_utf8(out).unwrap(), None)
    }

    fn test_limits() -> RestoreLimits {
        RestoreLimits {
            buffer_bytes: 1_000_000,
            decoded_feed_bytes: 1_000_000,
            holdback_bytes: 1_000_000,
            channels: 1024,
            output_entries: 8192,
        }
    }

    fn sse_delta(content: &str) -> String {
        let event = json!({"choices": [{"delta": {"content": content}}]});
        format!("data: {event}\n\n")
    }

    #[test]
    fn holdback_over_old_caps_holds_whole_suspect_suffix() {
        // ERIS1-13: the old caps (token 8192, PEM/detection
        // 16384) drained the identifying head and emitted the
        // secret tail verbatim. The suspect suffix is now held
        // whole; emit_safe enforces the hard cap by failing the
        // stream instead of leaking.
        let outcome = outcome(Vault::default(), true);
        let out_vault = Vault::default();
        let token = format!("hello {}", "a".repeat(20_000));
        assert_eq!(
            output_holdback(&token, &outcome, &out_vault).0,
            20_000,
            "over-cap token run must hold whole"
        );
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}",
            "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo=\n".repeat(600)
        );
        assert_eq!(
            output_holdback(&pem, &outcome, &out_vault).0,
            pem.len(),
            "over-cap PEM must hold whole"
        );
    }

    #[tokio::test]
    async fn stream_over_cap_pem_tail_never_emits_verbatim() {
        // >20KiB PEM in small deltas: no body line, above all the
        // tail canary after the old 16KiB cap, may survive; prose
        // after the END line still streams.
        let line = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5ejAxMjM0NTY3ODk=\n";
        let tail = "VEFJTFNBQkNERUYwMTIzNDU2Nzg5QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo=\n";
        let mut chunks: Vec<String> = vec!["-----BEGIN PRIVATE KEY-----\n".to_string()];
        for _ in 0..30 {
            chunks.push(line.repeat(10));
        }
        chunks.push(tail.to_string());
        chunks.push("-----END PRIVATE KEY-----\n after".to_string());
        let events: String = chunks
            .iter()
            .map(|chunk| {
                let event = json!({"choices": [{"delta": {"content": chunk}}]});
                format!("data: {event}\n\n")
            })
            .collect::<Vec<_>>()
            .concat()
            + "data: [DONE]\n\n";
        let resp = Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(events))
            .unwrap();
        let text = body_text(restore_response(resp, outcome(Vault::default(), true))).await;
        assert!(!text.contains("VEFJTFNBQkNERUY"), "PEM tail leaked: {text}");
        assert!(!text.contains("QUJDREVGR0hJSktM"), "PEM body leaked: {text}");
        assert!(text.contains("[SECRET:private-key:"), "PEM label missing: {text}");
        assert!(text.contains("after"), "prose after PEM lost: {text}");
    }

    #[tokio::test]
    async fn stream_over_cap_token_tail_never_emits_verbatim() {
        // A known-shape token far beyond the old 8192 token-run
        // cap, split across deltas: the tail must not emit once
        // the head has masked.
        let secret = format!("sk-proj-{}", "a1".repeat(10_000));
        let mut chunks: Vec<String> = secret
            .as_bytes()
            .chunks(1000)
            .map(|part| String::from_utf8(part.to_vec()).unwrap())
            .collect();
        chunks.push(" done".to_string());
        let events: String = chunks
            .iter()
            .map(|chunk| {
                let event = json!({"choices": [{"delta": {"content": chunk}}]});
                format!("data: {event}\n\n")
            })
            .collect::<Vec<_>>()
            .concat()
            + "data: [DONE]\n\n";
        let resp = Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(events))
            .unwrap();
        let text = body_text(restore_response(resp, outcome(Vault::default(), true))).await;
        assert!(!text.contains("a1a1a1a1a1a1"), "token tail leaked");
        assert!(text.contains("[SECRET:openai:"), "token label missing: {text}");
        assert!(text.contains("done"), "prose after token lost: {text}");
    }

    #[tokio::test]
    async fn stream_buffer_bounds_fail_closed_family() {
        // ERIS1-04/13 family with injected tiny limits: every
        // buffering surface refuses past its cap instead of
        // growing or emitting uninspected bytes.
        // Suspect holdback past the hard cap.
        let resp = Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(sse_delta(&"a".repeat(2000))))
            .unwrap();
        let limits = RestoreLimits {
            holdback_bytes: 1024,
            ..test_limits()
        };
        let (text, err) =
            body_collect(restore_response_with_limits(resp, outcome(Vault::default(), true), limits))
                .await;
        assert!(err.is_some(), "holdback cap must fail the stream: {text}");
        assert!(!text.contains(&"a".repeat(100)), "held tail emitted: {text}");

        // SSE raw buffer with no event boundary inside the cap.
        let resp = Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(format!("data: {}", "b".repeat(8000))))
            .unwrap();
        let limits = RestoreLimits {
            buffer_bytes: 4096,
            ..test_limits()
        };
        let (text, err) =
            body_collect(restore_response_with_limits(resp, outcome(Vault::default(), true), limits))
                .await;
        assert!(err.is_some(), "SSE buffer cap must fail: {text}");
        assert!(!text.contains(&"b".repeat(100)), "raw buffer emitted: {text}");

        // Non-SSE whole-body buffer.
        let resp = Response::builder()
            .header("content-type", "application/json")
            .body(axum::body::Body::from(format!(
                "{{\"content\":\"{}\"}}",
                "c".repeat(8000)
            )))
            .unwrap();
        let (text, err) =
            body_collect(restore_response_with_limits(resp, outcome(Vault::default(), true), limits))
                .await;
        assert!(err.is_some(), "whole-body cap must fail: {text}");
        assert!(!text.contains(&"c".repeat(100)), "whole body emitted: {text}");

        // Binary pending buffer.
        let vault = Vault {
            entries: vec![("[SECRET:gateway:1]".into(), "gateway-canary-123456".into())],
            ..Default::default()
        };
        let resp = Response::builder()
            .header("content-type", "application/octet-stream")
            .body(axum::body::Body::from(vec![7u8; 8000]))
            .unwrap();
        let (text, err) =
            body_collect(restore_response_with_limits(resp, outcome(vault, true), limits)).await;
        assert!(err.is_some(), "binary buffer cap must fail: {text}");

        // Queued events behind a total holdback.
        let events: String = (0..20).map(|_| sse_delta(&"d".repeat(500))).collect();
        let resp = Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(events))
            .unwrap();
        let (text, err) =
            body_collect(restore_response_with_limits(resp, outcome(Vault::default(), true), limits))
                .await;
        assert!(err.is_some(), "queue buffer cap must fail: {text}");
        assert!(!text.contains(&"d".repeat(100)), "queued tail emitted: {text}");

        // Channel count.
        let event = json!({"choices": [{"delta": {
            "content": "hi ",
            "reasoning_content": "think "
        }}]});
        let resp = Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(format!("data: {event}\n\n")))
            .unwrap();
        let limits = RestoreLimits {
            channels: 1,
            ..test_limits()
        };
        let (text, err) =
            body_collect(restore_response_with_limits(resp, outcome(Vault::default(), true), limits))
                .await;
        assert!(err.is_some(), "channel cap must fail: {text}");

        // Minted output-vault entries.
        let events: String = (0..6)
            .map(|i| sse_delta(&format!("sk-proj-outputcanary{i}1234567890abcdef ")))
            .collect();
        let resp = Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(events))
            .unwrap();
        let limits = RestoreLimits {
            output_entries: 4,
            ..test_limits()
        };
        let (text, err) =
            body_collect(restore_response_with_limits(resp, outcome(Vault::default(), true), limits))
                .await;
        assert!(err.is_some(), "output vault cap must fail: {text}");
        assert!(!text.contains("outputcanary"), "minted secret emitted: {text}");
    }

    #[tokio::test]
    async fn decoder_expansion_is_bounded_and_normal_gzip_still_masks() {
        use std::io::Write;
        // Zip-bomb frame: small compressed, expansion past cap.
        let mut encoder =
            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&vec![0u8; 100_000]).unwrap();
        let bomb = encoder.finish().unwrap();
        let resp = Response::builder()
            .header("content-type", "application/json")
            .header("content-encoding", "gzip")
            .body(axum::body::Body::from(bomb))
            .unwrap();
        let limits = RestoreLimits {
            decoded_feed_bytes: 4096,
            ..test_limits()
        };
        let (text, err) =
            body_collect(restore_response_with_limits(resp, outcome(Vault::default(), true), limits))
                .await;
        assert!(err.is_some(), "decoder cap must fail: {text}");

        // Ordinary gzip body still decodes and masks.
        let payload = json!({"choices": [{"message": {"content":
            "key sk-proj-gzipcanary1234567890abcdef"}}]})
        .to_string();
        let mut encoder =
            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(payload.as_bytes()).unwrap();
        let compressed = encoder.finish().unwrap();
        let resp = Response::builder()
            .header("content-type", "application/json")
            .header("content-encoding", "gzip")
            .body(axum::body::Body::from(compressed))
            .unwrap();
        let (text, err) =
            body_collect(restore_response_with_limits(resp, outcome(Vault::default(), true), limits))
                .await;
        assert!(err.is_none(), "normal gzip must pass: {err:?} {text}");
        assert!(!text.contains("gzipcanary"), "gzip secret leaked: {text}");
        assert!(text.contains("[SECRET:openai:"), "gzip label missing: {text}");
    }

    #[test]
    fn holdback_keeps_split_token_and_keyword_context() {
        let outcome = outcome(Vault::default(), true);
        let out_vault = Vault::default();
        // Trailing token held whole.
        assert_eq!(
            output_holdback("hello sk-proj-abc", &outcome, &out_vault).0,
            "sk-proj-abc".len()
        );
        // Keyword + separator held so the value delta keeps context.
        let text = "set api_key = ";
        assert_eq!(output_holdback(text, &outcome, &out_vault).0, "api_key = ".len());
        // Ordinary prose: only the last word waits.
        assert_eq!(
            output_holdback("the answer is forty", &outcome, &out_vault).0,
            "forty".len()
        );
    }
}
