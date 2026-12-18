//! Backup / export / restore of the gateway's persisted state.
//!
//! # What a backup contains
//!
//! Every document this fork persists under `$DATA_DIR` that the dashboard can
//! write — and nothing else:
//!
//! | File | Owner | Holds |
//! |---|---|---|
//! | `settings.json` | [`SettingsStore`] | dashboard-edited defaults |
//! | `combos.json` | [`ComboStore`] | dashboard-managed combos |
//! | `quotas.json` | [`QuotaStore`] | per-provider quota overrides |
//! | `provider-connections.json` | [`ProviderConnectionStore`] | managed providers |
//! | `provider-connection-extras.json` | [`ProviderConnectionStore`] | header/timeout sidecar |
//! | `api-keys.json` | [`ApiKeyStore`] | dashboard-issued API keys |
//! | `dashboard-auth.json` | [`AuthStore`] | admin password hash + salt |
//! | `proxies.json` | proxy store | proxy registry, assignments, chain |
//! | `quota-limits.json` | quota tracker | provider/account budgets |
//! | `custom-system-prompt.txt` | app state | gateway-wide system prompt |
//!
//! Deliberately **not** included: `omniroute.toml` (a hand-authored config file,
//! not state the dashboard owns), logs, request history, and anything the
//! process keeps only in memory. A backup restores *what the UI edits*; it is
//! not a copy of the whole data directory.
//!
//! # Why the files are copied verbatim instead of re-serialised
//!
//! Each store above already owns a well-tested serializer and a strict
//! `validate()` on the way in. A backup that re-serialised through the parsed
//! types would need its own knowledge of every field, would silently drop
//! fields it did not know about, and would turn a backup taken by a newer
//! build into data loss on restore. Copying the bytes keeps three properties
//! that matter for a backup:
//!
//! - **Forward compatibility.** A document written by any build loads back into
//!   that build, because it is the exact text that build wrote.
//! - **Fidelity.** Unknown or newly-added fields survive a round trip through
//!   an older binary.
//! - **Simplicity.** The manifest is a file list, not a schema mirror.
//!
//! The trade-off is that a backup cannot be validated field-by-field at export
//! time. That is covered on the *restore* side: every restored document is
//! parsed and validated by the same store that will load it, and the whole
//! restore is staged before a single live file is replaced.
//!
//! # Redaction, and why the default is *no secrets*
//!
//! A backup is the most dangerous file this gateway can produce: verbatim, it
//! carries upstream API keys, the admin password hash, and dashboard-issued
//! keys. Export therefore defaults to **redacted** — the secret-bearing fields
//! are masked with the same [`mask_secret`] the API uses — and full-fidelity
//! export is an explicit opt-in whose response is `Cache-Control: no-store` and
//! whose download filename says so.
//!
//! # Restore is all-or-nothing
//!
//! A restore validates every document, then writes each one through
//! [`crate::write_secret_file`] (temp file + `rename`, mode 0600). Files are
//! staged one at a time, so a mid-restore failure leaves a *mixture* of old and
//! new documents rather than a corrupt one. That is the honest limit of a
//! filesystem restore without a transaction, and it is documented on the
//! handler rather than papered over.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// A file the gateway persists and a backup covers.
///
/// `secret` marks documents that carry credentials verbatim; a redacted export
/// masks them and a restore from a redacted backup would destroy the real
/// values, so the manifest records which mode produced it.
struct TrackedFile {
    name: &'static str,
    secret: bool,
    /// Plain-text document (not JSON): copied verbatim in both modes.
    text: bool,
}

/// Every document a backup covers, in a stable order.
const TRACKED: &[TrackedFile] = &[
    TrackedFile {
        name: "settings.json",
        // proxy_defaults.egress_proxy_url may embed user:password@.
        secret: true,
        text: false,
    },
    TrackedFile {
        name: "combos.json",
        secret: false,
        text: false,
    },
    TrackedFile {
        name: "quotas.json",
        secret: false,
        text: false,
    },
    TrackedFile {
        name: "provider-connections.json",
        secret: true,
        text: false,
    },
    TrackedFile {
        name: "provider-connection-extras.json",
        secret: true,
        text: false,
    },
    TrackedFile {
        name: "api-keys.json",
        secret: true,
        text: false,
    },
    TrackedFile {
        name: "dashboard-auth.json",
        secret: true,
        text: false,
    },
    TrackedFile {
        name: "proxies.json",
        secret: true,
        text: false,
    },
    TrackedFile {
        name: "quota-limits.json",
        secret: false,
        text: false,
    },
    TrackedFile {
        name: "secret-redaction.json",
        // Config + counters + per-key overrides only; the vault itself is
        // per-request RAM and is never persisted, so nothing secret here.
        secret: false,
        text: false,
    },
    TrackedFile {
        name: "custom-system-prompt.txt",
        secret: false,
        text: true,
    },
];

/// Backup format version. Bumped only for a change a reader must understand.
pub const FORMAT_VERSION: u32 = 1;

/// One document inside a backup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupFile {
    /// File name under `$DATA_DIR`.
    pub name: String,
    /// The document's JSON text, verbatim from disk (or `null` when the file
    /// did not exist at export time).
    pub json: Option<String>,
    /// Was this document present on disk when the backup was taken?
    pub present: bool,
}

/// A complete backup: a manifest plus one entry per tracked document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Backup {
    /// Format version, so a future reader can reject or migrate.
    pub format_version: u32,
    /// `redacted` or `full`. A `redacted` backup has credentials masked and
    /// must not be restored over a live deployment.
    pub mode: String,
    /// When the backup was taken (ms since the Unix epoch).
    pub created_at_ms: u128,
    /// The build that produced it, for diagnostics.
    pub app_version: String,
    /// Tracked documents, keyed by file name so the order is stable and a
    /// restore can look one up without scanning.
    pub files: Vec<BackupFile>,
}

impl Backup {
    /// The entry for `name`, if the backup carries it.
    pub fn file(&self, name: &str) -> Option<&BackupFile> {
        self.files.iter().find(|f| f.name == name)
    }

    /// True when this backup was taken with credentials masked. Such a backup
    /// restores structure but not secrets, so the handler refuses it by
    /// default.
    pub fn is_redacted(&self) -> bool {
        self.mode == "redacted"
    }
}

/// Read every tracked document from `data_dir` into a [`Backup`].
///
/// `redacted` masks the credential-bearing fields of the secret documents. A
/// file that does not exist is recorded as absent rather than omitted, so a
/// restore onto a fresh deployment can tell "empty" from "not tracked".
pub fn export(data_dir: &Path, redacted: bool) -> Result<Backup, String> {
    let mut files = Vec::with_capacity(TRACKED.len());
    for tracked in TRACKED {
        let path = data_dir.join(tracked.name);
        let json = match std::fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(format!(
                    "{} could not be read ({e}); refusing to export an incomplete backup",
                    tracked.name
                ))
            }
        };
        let planned = match json {
            None => BackupFile {
                name: tracked.name.to_string(),
                json: None,
                present: false,
            },
            Some(text) if redacted && tracked.secret => BackupFile {
                name: tracked.name.to_string(),
                json: Some(redact_document(tracked.name, &text).map_err(|e| {
                    format!(
                        "refusing redacted export of {}: {e}",
                        tracked.name
                    )
                })?),
                present: true,
            },
            Some(text) => {
                if !tracked.text {
                    serde_json::from_str::<serde_json::Value>(&text).map_err(|e| {
                        format!(
                            "{} is not valid JSON ({e}); refusing to export a broken backup",
                            tracked.name
                        )
                    })?;
                }
                BackupFile {
                    name: tracked.name.to_string(),
                    json: Some(text),
                    present: true,
                }
            }
        };
        files.push(planned);
    }

    Ok(Backup {
        format_version: FORMAT_VERSION,
        mode: if redacted { "redacted" } else { "full" }.to_string(),
        created_at_ms: crate::server::security::now_ms(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        files,
    })
}

/// Mask the credential fields of one secret document.
///
/// Kept as a per-file match rather than a generic walk: each store's shape is
/// known, and a generic "mask anything that looks like a key" pass would either
/// miss fields or corrupt non-secret ones.
fn redact_document(name: &str, text: &str) -> Result<String, String> {
    match name {
        "settings.json" => redact_settings(text),
        "provider-connections.json" => redact_connections(text),
        "provider-connection-extras.json" => redact_extras(text),
        "api-keys.json" => redact_api_keys(text),
        "dashboard-auth.json" => redact_dashboard_auth(text),
        "proxies.json" => redact_proxies(text),
        other => Err(format!("no redactor for tracked file {other}")),
    }
}

fn parse_redactable(text: &str) -> Result<serde_json::Value, String> {
    serde_json::from_str(text)
        .map_err(|e| format!("document is not valid JSON ({e}); cannot redact safely"))
}

fn finish_redaction(value: &serde_json::Value) -> Result<String, String> {
    serde_json::to_string_pretty(value)
        .map_err(|e| format!("redacted document could not be serialised ({e})"))
}

fn mask_string_field(
    object: &mut serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> Result<(), String> {
    match object.get(field) {
        None | Some(serde_json::Value::Null) => Ok(()),
        Some(serde_json::Value::String(raw)) => {
            let masked = mask(raw);
            object.insert(field.to_string(), serde_json::json!(masked));
            Ok(())
        }
        Some(_) => Err(format!("field {field} is not a string; cannot redact safely")),
    }
}

fn mask_proxy_field(
    object: &mut serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> Result<(), String> {
    match object.get(field) {
        None | Some(serde_json::Value::Null) => Ok(()),
        Some(serde_json::Value::String(raw)) => {
            let masked = crate::server::settings_store::mask_proxy_url(Some(raw))
                .unwrap_or_default();
            object.insert(field.to_string(), serde_json::json!(masked));
            Ok(())
        }
        Some(_) => Err(format!("field {field} is not a string; cannot redact safely")),
    }
}

/// Defence in depth for unknown/future fields in a secret document: mask any
/// value whose key is credential-shaped, wherever it nests. Masking a
/// same-named non-secret in a *redacted* export is acceptable; leaking one
/// is not.
fn redact_credential_shaped(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            for (key, slot) in object.iter_mut() {
                let normalized: String = key
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .flat_map(|c| c.to_lowercase())
                    .collect();
                match normalized.as_str() {
                    "apikey" | "accesstoken" | "refreshtoken" | "idtoken" | "password"
                    | "passwordsha256" | "salt" | "secret" | "clientsecret" | "authorization"
                    | "cookie" | "key" | "relaytoken" | "username" => {
                        if let Some(raw) = slot.as_str() {
                            *slot = serde_json::json!(mask(raw));
                        } else if !slot.is_null() {
                            *slot = serde_json::Value::Null;
                        }
                    }
                    "proxyurl" | "egressproxyurl" => {
                        if let Some(raw) = slot.as_str() {
                            *slot = serde_json::json!(
                                crate::server::settings_store::mask_proxy_url(Some(raw))
                                    .unwrap_or_default()
                            );
                        } else if !slot.is_null() {
                            *slot = serde_json::Value::Null;
                        }
                    }
                    "providerspecificdata" => {
                        *slot = serde_json::Value::Null;
                    }
                    _ => redact_credential_shaped(slot),
                }
            }
        }
        serde_json::Value::Array(rows) => {
            for row in rows {
                redact_credential_shaped(row);
            }
        }
        _ => {}
    }
}

fn redact_settings(text: &str) -> Result<String, String> {
    let mut value = parse_redactable(text)?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| "settings document is not an object; cannot redact safely".to_string())?;
    if let Some(proxy_defaults) = object.get_mut("proxy_defaults") {
        let proxy_defaults = proxy_defaults.as_object_mut().ok_or_else(|| {
            "settings proxy_defaults is not an object; cannot redact safely".to_string()
        })?;
        mask_proxy_field(proxy_defaults, "egress_proxy_url")?;
        mask_proxy_field(proxy_defaults, "egressProxyUrl")?;
    }
    redact_credential_shaped(&mut value);
    finish_redaction(&value)
}

fn redact_connections(text: &str) -> Result<String, String> {
    let mut value = parse_redactable(text)?;
    let rows = value.as_array_mut().ok_or_else(|| {
        "provider connections document is not an array; cannot redact safely".to_string()
    })?;
    for row in rows {
        let object = row.as_object_mut().ok_or_else(|| {
            "provider connection row is not an object; cannot redact safely".to_string()
        })?;
        for field in ["api_key", "apiKey"] {
            mask_string_field(object, field)?;
        }
        for field in ["proxy_url", "proxyUrl"] {
            mask_proxy_field(object, field)?;
        }
        if let Some(oauth) = object.get_mut("oauth") {
            if !oauth.is_null() {
                let oauth = oauth.as_object_mut().ok_or_else(|| {
                    "provider connection oauth is not an object; cannot redact safely"
                        .to_string()
                })?;
                for field in [
                    "access_token",
                    "accessToken",
                    "refresh_token",
                    "refreshToken",
                    "id_token",
                    "idToken",
                ] {
                    mask_string_field(oauth, field)?;
                }
                for field in ["provider_specific_data", "providerSpecificData"] {
                    if oauth.contains_key(field) {
                        oauth.insert(field.to_string(), serde_json::Value::Null);
                    }
                }
            }
        }
    }
    redact_credential_shaped(&mut value);
    finish_redaction(&value)
}

fn redact_extras(text: &str) -> Result<String, String> {
    let mut value = parse_redactable(text)?;
    let object = value.as_object_mut().ok_or_else(|| {
        "connection extras document is not an object; cannot redact safely".to_string()
    })?;
    for (_, extras) in object.iter_mut() {
        let extras = extras.as_object_mut().ok_or_else(|| {
            "connection extras row is not an object; cannot redact safely".to_string()
        })?;
        if let Some(headers) = extras.get_mut("headers") {
            let headers = headers.as_array_mut().ok_or_else(|| {
                "connection extras headers is not an array; cannot redact safely".to_string()
            })?;
            for header in headers {
                let header = header.as_object_mut().ok_or_else(|| {
                    "connection extras header is not an object; cannot redact safely".to_string()
                })?;
                match header.get("value") {
                    None | Some(serde_json::Value::Null) => {}
                    Some(serde_json::Value::String(raw)) => {
                        let masked =
                            crate::server::providers_admin::mask_header_value(raw);
                        header.insert("value".to_string(), serde_json::json!(masked));
                    }
                    Some(_) => {
                        return Err(
                            "connection extras header value is not a string; cannot redact safely"
                                .to_string(),
                        )
                    }
                }
            }
        }
    }
    redact_credential_shaped(&mut value);
    finish_redaction(&value)
}

fn redact_proxies(text: &str) -> Result<String, String> {
    let mut value = parse_redactable(text)?;
    let object = value.as_object_mut().ok_or_else(|| {
        "proxies document is not an object; cannot redact safely".to_string()
    })?;
    if let Some(proxies) = object.get_mut("proxies") {
        let rows = proxies.as_array_mut().ok_or_else(|| {
            "proxies list is not an array; cannot redact safely".to_string()
        })?;
        for row in rows {
            let row = row.as_object_mut().ok_or_else(|| {
                "proxy row is not an object; cannot redact safely".to_string()
            })?;
            mask_proxy_field(row, "url")?;
            for field in ["username", "password", "relay_token", "relayToken"] {
                mask_string_field(row, field)?;
            }
        }
    }
    redact_credential_shaped(&mut value);
    finish_redaction(&value)
}

fn redact_api_keys(text: &str) -> Result<String, String> {
    let mut value = parse_redactable(text)?;
    let rows = value.as_array_mut().ok_or_else(|| {
        "api keys document is not an array; cannot redact safely".to_string()
    })?;
    for row in rows {
        let object = row.as_object_mut().ok_or_else(|| {
            "api key row is not an object; cannot redact safely".to_string()
        })?;
        mask_string_field(object, "key")?;
    }
    redact_credential_shaped(&mut value);
    finish_redaction(&value)
}

fn redact_dashboard_auth(text: &str) -> Result<String, String> {
    let mut value = parse_redactable(text)?;
    let object = value.as_object_mut().ok_or_else(|| {
        "dashboard auth document is not an object; cannot redact safely".to_string()
    })?;
    for field in ["password_sha256", "salt"] {
        mask_string_field(object, field)?;
    }
    redact_credential_shaped(&mut value);
    finish_redaction(&value)
}

/// Mask one credential the same way the API masks it.
fn mask(raw: &str) -> String {
    crate::server::settings_store::mask_secret(Some(raw)).unwrap_or_default()
}

/// Outcome of a restore, for the handler's response body.
#[derive(Debug, Serialize)]
pub struct RestoreReport {
    /// Documents written.
    pub written: Vec<String>,
    /// Documents the backup recorded but that had no content (the export saw
    /// no file). Left untouched on disk rather than deleted.
    pub skipped_absent: Vec<String>,
    /// Documents whose bytes did not change, so no write was needed.
    pub unchanged: Vec<String>,
}

/// Restore a backup over `data_dir`.
///
/// Every document is validated *before* any write, so a backup that fails
/// validation cannot half-apply. Writes then go through
/// [`crate::write_secret_file`], matching how each store persists.
///
/// `allow_redacted` must be true for a backup whose credentials are masked;
/// otherwise the restore is refused, because writing `sk****` over a real key
/// would destroy a credential silently.
pub fn restore(
    data_dir: &Path,
    backup: &Backup,
    allow_redacted: bool,
) -> Result<RestoreReport, String> {
    if backup.format_version != FORMAT_VERSION {
        return Err(format!(
            "unsupported backup format version {} (this build reads {FORMAT_VERSION})",
            backup.format_version
        ));
    }
    if backup.is_redacted() && !allow_redacted {
        return Err(
            "this backup was exported with secrets redacted; restoring it would replace live \
             credentials with masked placeholders. Pass allow_redacted=true only if you intend \
             to type the real values back in afterwards."
                .to_string(),
        );
    }
    if backup.mode != "redacted" && backup.mode != "full" {
        return Err(format!("unknown backup mode \"{}\"", backup.mode));
    }

    reject_unknown_entries(backup)?;

    // ── validate everything before writing anything ──────────────────────
    let mut plan: Vec<(&'static str, String)> = Vec::new();
    let mut skipped_absent = Vec::new();
    for tracked in TRACKED {
        let Some(entry) = backup.file(tracked.name) else {
            // A backup from an older build may not carry every document. That
            // is not an error: the missing ones stay as they are on disk.
            skipped_absent.push(tracked.name.to_string());
            continue;
        };
        let Some(text) = entry.json.as_deref().filter(|s| !s.trim().is_empty()) else {
            skipped_absent.push(tracked.name.to_string());
            continue;
        };
        validate_document(tracked.name, text)
            .map_err(|e| format!("refusing to restore {}: {e}", tracked.name))?;
        plan.push((tracked.name, text.to_string()));
    }

    // ── write ─────────────────────────────────────────────────────────────
    let mut written = Vec::new();
    let mut unchanged = Vec::new();
    for (name, text) in plan {
        let path = data_dir.join(name);
        let existing = std::fs::read_to_string(&path).ok();
        if existing.as_deref() == Some(text.as_str()) {
            unchanged.push(name.to_string());
            continue;
        }
        crate::write_secret_file(&path, &text)
            .map_err(|e| format!("writing {name} failed: {e}"))?;
        written.push(name.to_string());
    }

    Ok(RestoreReport {
        written,
        skipped_absent,
        unchanged,
    })
}

/// Parse-and-validate one restored document with the store that will load it.
///
/// This is the safety net that a verbatim export needs: the bytes are not
/// re-serialised on the way out, so they are checked here on the way in.
fn reject_unknown_entries(backup: &Backup) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for entry in &backup.files {
        if !TRACKED.iter().any(|t| t.name == entry.name) {
            return Err(format!(
                "backup contains unknown document \"{}\"; refusing to silently ignore it",
                entry.name
            ));
        }
        if !seen.insert(entry.name.as_str()) {
            return Err(format!(
                "backup contains duplicate document \"{}\"",
                entry.name
            ));
        }
    }
    Ok(())
}

fn validate_document(name: &str, text: &str) -> Result<(), String> {
    match name {
        "settings.json" => {
            let doc: crate::server::settings::Settings = serde_json::from_str(text)
                .map_err(|e| format!("invalid settings document: {e}"))?;
            let errors = crate::server::settings::Settings::validate(&doc);
            if errors.is_empty() {
                Ok(())
            } else {
                Err(errors.join("; "))
            }
        }
        "combos.json" => {
            serde_json::from_str::<Vec<crate::server::combos_admin::ManagedCombo>>(text)
                .map(|_| ())
                .map_err(|e| format!("invalid combos document: {e}"))
        }
        "quotas.json" => {
            serde_json::from_str::<Vec<crate::server::combos_admin::QuotaOverride>>(text)
                .map(|_| ())
                .map_err(|e| format!("invalid quotas document: {e}"))
        }
        "provider-connections.json" => {
            serde_json::from_str::<Vec<crate::server::providers_admin::ProviderConnection>>(text)
                .map(|_| ())
                .map_err(|e| format!("invalid provider connections document: {e}"))
        }
        "provider-connection-extras.json" => serde_json::from_str::<
            std::collections::HashMap<String, crate::server::providers_admin::ConnectionExtras>,
        >(text)
        .map(|_| ())
        .map_err(|e| format!("invalid connection extras document: {e}")),
        "api-keys.json" => serde_json::from_str::<Vec<crate::server::security::ApiKeyEntry>>(text)
            .map(|_| ())
            .map_err(|e| format!("invalid api keys document: {e}")),
        "dashboard-auth.json" => {
            serde_json::from_str::<crate::server::security::DashboardAuth>(text)
                .map(|_| ())
                .map_err(|e| format!("invalid dashboard auth document: {e}"))
        }
        "proxies.json" => crate::server::proxies_admin::validate_store_document(text)
            .map_err(|e| format!("invalid proxies document: {e}")),
        "quota-limits.json" => {
            serde_json::from_str::<crate::router::quota::QuotaLimits>(text)
                .map(|_| ())
                .map_err(|e| format!("invalid quota limits document: {e}"))
        }
        "secret-redaction.json" => {
            serde_json::from_str::<crate::server::secret_redaction::SecretRedactionConfig>(text)
                .map(|_| ())
                .map_err(|e| format!("invalid secret-redaction document: {e}"))
        }
        "custom-system-prompt.txt" => Ok(()),
        other => Err(format!("unknown tracked file \"{other}\"")),
    }
}

/// A default download file name: `omniroute-backup-<UTC stamp>[-full].json`.
///
/// A stable, sortable name means several backups in one folder order by time
/// and a full-fidelity backup is identifiable from its name alone — which
/// matters because that is the file that must be handled carefully.
pub fn suggested_filename(backup: &Backup) -> String {
    let stamp = format_utc_stamp(backup.created_at_ms);
    let suffix = if backup.is_redacted() { "" } else { "-full" };
    format!("omniroute-backup-{stamp}{suffix}.json")
}

/// `1700000000000` → `20231114-221320`. Derived without a date crate: the
/// crate has no `chrono`, and a backup name does not justify adding one.
fn format_utc_stamp(ms: u128) -> String {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (hour, minute, second) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// Howard Hinnant's `civil_from_days`: days since the Unix epoch → (y, m, d).
/// Exact for every date a `u128` millisecond stamp can represent.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The backup summary the dashboard shows before a restore: what the file
/// carries, without dumping every document.
#[derive(Debug, Serialize)]
pub struct BackupSummary {
    pub format_version: u32,
    pub mode: String,
    pub created_at_ms: u128,
    pub app_version: String,
    /// One row per document: name, present, and byte size.
    pub documents: Vec<DocumentSummary>,
    /// Total bytes across all present documents.
    pub total_bytes: usize,
}

/// One row of [`BackupSummary`].
#[derive(Debug, Serialize)]
pub struct DocumentSummary {
    pub name: String,
    pub present: bool,
    pub bytes: usize,
}

impl Backup {
    /// Summarise without exposing document bodies — safe to render in the UI
    /// on an upload preview.
    pub fn summary(&self) -> BackupSummary {
        let documents: Vec<DocumentSummary> = TRACKED
            .iter()
            .map(|tracked| {
                let entry = self.file(tracked.name);
                DocumentSummary {
                    name: tracked.name.to_string(),
                    present: entry.map(|e| e.present).unwrap_or(false),
                    bytes: entry
                        .and_then(|e| e.json.as_deref())
                        .map(|s| s.len())
                        .unwrap_or(0),
                }
            })
            .collect();
        BackupSummary {
            format_version: self.format_version,
            mode: self.mode.clone(),
            created_at_ms: self.created_at_ms,
            app_version: self.app_version.clone(),
            total_bytes: documents.iter().map(|d| d.bytes).sum(),
            documents,
        }
    }
}

/// Parse an uploaded backup document, rejecting anything that is not one
/// before the handler reaches the filesystem.
pub fn parse_upload(bytes: &[u8]) -> Result<Backup, String> {
    // Cap the accepted size: these documents are kilobytes, and a backup is
    // pasted or uploaded by hand, so a multi-megabyte body is a mistake or an
    // attempt to exhaust memory rather than a real backup.
    const MAX_BYTES: usize = 8 * 1024 * 1024;
    if bytes.len() > MAX_BYTES {
        return Err(format!(
            "backup is {} bytes, over the {MAX_BYTES}-byte limit",
            bytes.len()
        ));
    }
    let backup: Backup =
        serde_json::from_slice(bytes).map_err(|e| format!("not a valid backup document: {e}"))?;
    reject_unknown_entries(&backup)?;
    Ok(backup)
}

#[cfg(test)]
mod backup_tests {
    use super::*;

    fn data_dir_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        dir
    }

    const SETTINGS_JSON: &str = r#"{
        "compression_defaults": {"enabled": true, "default_mode": "lite"},
        "updated_at_ms": 5
    }"#;

    const CONNECTIONS_JSON: &str = r#"[{
        "id": "conn_1", "provider": "openai", "label": "Primary",
        "api_key": "sk-live-abcdefghijklmnop", "proxy_url": "http://user:pass@proxy.internal:8080",
        "enabled": true
    }]"#;

    const EXTRAS_JSON: &str = r#"{
        "conn_1": {"headers": [{"name": "x-api-key", "value": "sk-hdr-live-1234567890"}]}
    }"#;

    const API_KEYS_JSON: &str = r#"[{
        "id": "key_1", "name": "agent", "key": "or-abcdefghijkl", "enabled": true
    }]"#;

    const AUTH_JSON: &str = r#"{
        "password_sha256": "deadbeefdeadbeef", "salt": "cafebabecafebabe", "created_at_ms": 1
    }"#;

    #[test]
    fn full_export_contains_every_tracked_document_verbatim() {
        let dir = data_dir_with(&[
            ("settings.json", SETTINGS_JSON),
            ("combos.json", "[]"),
            ("provider-connections.json", CONNECTIONS_JSON),
        ]);
        let backup = export(dir.path(), false).unwrap();

        assert_eq!(backup.mode, "full");
        assert_eq!(backup.format_version, FORMAT_VERSION);
        // Absent documents are recorded as absent, not omitted.
        let quotas = backup
            .file("quotas.json")
            .expect("tracked even when absent");
        assert!(!quotas.present && quotas.json.is_none());

        // Verbatim: the exported text is exactly what is on disk.
        assert_eq!(
            backup.file("settings.json").unwrap().json.as_deref(),
            Some(SETTINGS_JSON)
        );
        // And secrets survive a full export, because it is a real backup.
        let conns = backup.file("provider-connections.json").unwrap();
        assert!(
            conns
                .json
                .as_deref()
                .unwrap()
                .contains("sk-live-abcdefghijklmnop"),
            "full export must carry secrets verbatim"
        );
    }

    #[test]
    fn redacted_export_masks_keys_proxy_password_and_salt() {
        let dir = data_dir_with(&[
            ("provider-connections.json", CONNECTIONS_JSON),
            ("provider-connection-extras.json", EXTRAS_JSON),
            ("api-keys.json", API_KEYS_JSON),
            ("dashboard-auth.json", AUTH_JSON),
        ]);
        let backup = export(dir.path(), true).unwrap();
        assert_eq!(backup.mode, "redacted");
        assert!(backup.is_redacted());

        let blob = backup
            .files
            .iter()
            .filter_map(|f| f.json.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !blob.contains("sk-live-abcdefghijklmnop"),
            "upstream key leaked"
        );
        assert!(!blob.contains("user:pass@"), "proxy password leaked");
        assert!(
            !blob.contains("sk-hdr-live-1234567890"),
            "header credential leaked"
        );
        assert!(!blob.contains("or-abcdefghijkl"), "issued key leaked");
        assert!(!blob.contains("deadbeefdeadbeef"), "password hash leaked");
        assert!(!blob.contains("cafebabecafebabe"), "salt leaked");
        // Masked, not blanked: each secret is replaced in place so the value
        // still shows which field it came from and how it was shaped.
        assert!(blob.contains("sk****"), "api key not masked in place");
        assert!(blob.contains("or****"), "api key not masked in place");
        // The proxy URL keeps scheme + host and swaps only the password, so a
        // reader can still tell which proxy was configured.
        assert!(
            blob.contains("user:****@proxy.internal:8080"),
            "proxy password not masked in place"
        );
    }

    #[test]
    fn non_secret_documents_are_untouched_by_redaction() {
        let dir = data_dir_with(&[("settings.json", SETTINGS_JSON), ("combos.json", "[]")]);
        let backup = export(dir.path(), true).unwrap();
        // settings.json is re-serialised so its egress proxy URL can be
        // masked, but non-secret values survive; combos stay verbatim.
        let settings: serde_json::Value = serde_json::from_str(
            backup.file("settings.json").unwrap().json.as_deref().unwrap(),
        )
        .unwrap();
        assert_eq!(settings["updated_at_ms"], 5);
        assert_eq!(backup.file("combos.json").unwrap().json.as_deref(), Some("[]"));
    }

    #[test]
    fn redacted_export_masks_settings_egress_and_oauth_canaries() {
        let settings = r#"{"proxy_defaults":{"egress_proxy_url":"http://user:canary-settings-pass@proxy.internal:8080"},"updated_at_ms":5}"#;
        let connections = r#"[{"id":"c1","provider":"codex","api_key":"canary-api-key","oauth":{"access_token":"canary-access","refreshToken":"canary-refresh","id_token":"canary-id","expires_at":123,"project_id":"proj","provider_specific_data":{"nested":"canary-provider-data"}}}]"#;
        let dir = data_dir_with(&[
            ("settings.json", settings),
            ("provider-connections.json", connections),
        ]);
        let backup = export(dir.path(), true).unwrap();
        let blob = backup
            .files
            .iter()
            .filter_map(|f| f.json.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        for canary in [
            "canary-settings-pass",
            "canary-api-key",
            "canary-access",
            "canary-refresh",
            "canary-id",
            "canary-provider-data",
        ] {
            assert!(!blob.contains(canary), "{canary} leaked in redacted export");
        }
        assert!(blob.contains("user:****@proxy.internal:8080"));
        assert!(blob.contains("\"expires_at\": 123"));
        assert!(blob.contains("\"project_id\": \"proj\""));
        // Full export remains verbatim.
        let full = export(dir.path(), false).unwrap();
        assert_eq!(full.file("settings.json").unwrap().json.as_deref(), Some(settings));
    }

    #[test]
    fn redacted_export_fails_closed_on_corrupt_or_misshapen_secret_documents() {
        for (name, text) in [
            ("provider-connections.json", "[{\"api_key\":\"canary-truncated\""),
            ("provider-connections.json", "{\"api_key\":\"canary-shape\"}"),
            ("provider-connections.json", "[{\"api_key\":123}]"),
            ("provider-connections.json", "[{\"oauth\":\"canary-oauth\"}]"),
            ("provider-connection-extras.json", "[\"canary-extras\"]"),
            ("api-keys.json", "{\"key\":\"canary-key\"}"),
            ("dashboard-auth.json", "[\"canary-auth\"]"),
            ("settings.json", "[\"canary-settings\"]"),
        ] {
            let dir = data_dir_with(&[(name, text)]);
            let err = export(dir.path(), true).unwrap_err();
            assert!(err.contains(name), "{name}: unexpected error {err}");
            assert!(!err.contains("canary"), "error leaked canary: {err}");
        }
    }

    #[test]
    fn corrupt_live_document_refuses_to_export() {
        let dir = data_dir_with(&[("settings.json", "{not json")]);
        let err = export(dir.path(), false).unwrap_err();
        assert!(err.contains("settings.json"), "unexpected error: {err}");
    }

    #[test]
    fn round_trip_restores_byte_for_byte_into_a_fresh_directory() {
        let source = data_dir_with(&[
            ("settings.json", SETTINGS_JSON),
            ("provider-connections.json", CONNECTIONS_JSON),
            ("provider-connection-extras.json", EXTRAS_JSON),
            ("api-keys.json", API_KEYS_JSON),
        ]);
        let backup = export(source.path(), false).unwrap();

        let target = tempfile::tempdir().unwrap();
        let report = restore(target.path(), &backup, false).unwrap();

        assert!(report.written.contains(&"settings.json".to_string()));
        assert!(report
            .written
            .contains(&"provider-connections.json".to_string()));
        // Document-by-document equality with the source.
        for name in [
            "settings.json",
            "provider-connections.json",
            "api-keys.json",
        ] {
            let restored = std::fs::read_to_string(target.path().join(name)).unwrap();
            let original = std::fs::read_to_string(source.path().join(name)).unwrap();
            assert_eq!(restored, original, "{name} did not round-trip");
        }
    }

    #[test]
    fn restore_from_a_fresh_directory_reports_absent_documents_as_skipped() {
        let source = tempfile::tempdir().unwrap(); // nothing on disk
        let backup = export(source.path(), false).unwrap();
        let target = tempfile::tempdir().unwrap();
        let report = restore(target.path(), &backup, false).unwrap();

        assert!(report.written.is_empty());
        assert_eq!(report.skipped_absent.len(), TRACKED.len());
        // Nothing was created that the backup did not carry.
        assert!(!target.path().join("settings.json").exists());
    }

    #[test]
    fn re_restoring_identical_content_writes_nothing() {
        let dir = data_dir_with(&[("settings.json", SETTINGS_JSON)]);
        let backup = export(dir.path(), false).unwrap();
        let report = restore(dir.path(), &backup, false).unwrap();
        assert!(
            report.written.is_empty(),
            "unchanged documents must not be rewritten"
        );
        assert!(report.unchanged.contains(&"settings.json".to_string()));
    }

    #[test]
    fn redacted_backup_is_refused_without_the_explicit_flag() {
        let dir = data_dir_with(&[("provider-connections.json", CONNECTIONS_JSON)]);
        let backup = export(dir.path(), true).unwrap();

        let err = restore(dir.path(), &backup, false).unwrap_err();
        assert!(err.contains("redacted"), "unexpected error: {err}");

        // With the flag the same backup applies (structure survives, secrets
        // are placeholders) — that is exactly the documented caveat.
        let report = restore(dir.path(), &backup, true).unwrap();
        assert!(report
            .written
            .contains(&"provider-connections.json".to_string()));
        let restored =
            std::fs::read_to_string(dir.path().join("provider-connections.json")).unwrap();
        assert!(restored.contains("sk****"));
        assert!(!restored.contains("sk-live-abcdefghijklmnop"));
    }

    #[test]
    fn a_document_that_fails_validation_aborts_the_whole_restore() {
        // settings.json carries an out-of-bounds timeout: the store would
        // reject it, so the restore must too — and must not have written the
        // valid document sitting next to it.
        let bad_settings = r#"{
            "provider_defaults": {"request_timeout_ms": 1},
            "updated_at_ms": 5
        }"#;
        let backup = Backup {
            format_version: FORMAT_VERSION,
            mode: "full".into(),
            created_at_ms: 1,
            app_version: "test".into(),
            files: vec![
                BackupFile {
                    name: "settings.json".into(),
                    json: Some(bad_settings.into()),
                    present: true,
                },
                BackupFile {
                    name: "combos.json".into(),
                    json: Some("[]".into()),
                    present: true,
                },
            ],
        };

        let target = tempfile::tempdir().unwrap();
        let err = restore(target.path(), &backup, false).unwrap_err();
        assert!(err.contains("settings.json"), "unexpected error: {err}");
        assert!(
            err.contains("request_timeout_ms"),
            "unexpected error: {err}"
        );
        // All-or-nothing: the valid combos document was not written either.
        assert!(!target.path().join("combos.json").exists());
        assert!(!target.path().join("settings.json").exists());
    }

    #[test]
    fn a_future_format_version_is_rejected() {
        let backup = Backup {
            format_version: FORMAT_VERSION + 1,
            mode: "full".into(),
            created_at_ms: 1,
            app_version: "test".into(),
            files: vec![],
        };
        let dir = tempfile::tempdir().unwrap();
        let err = restore(dir.path(), &backup, false).unwrap_err();
        assert!(err.contains("format version"), "unexpected error: {err}");
    }

    #[test]
    fn restored_files_are_not_world_readable() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let source = data_dir_with(&[("api-keys.json", API_KEYS_JSON)]);
            let backup = export(source.path(), false).unwrap();
            let target = tempfile::tempdir().unwrap();
            restore(target.path(), &backup, false).unwrap();

            let mode = std::fs::metadata(target.path().join("api-keys.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(
                mode & 0o077,
                0,
                "restored secret must be 0600 (mode {mode:o})"
            );
        }
    }

    #[test]
    fn unknown_tracked_name_in_an_upload_is_rejected() {
        let backup = Backup {
            format_version: FORMAT_VERSION,
            mode: "full".into(),
            created_at_ms: 1,
            app_version: "test".into(),
            files: vec![BackupFile {
                name: "../../etc/passwd".into(),
                json: Some("root:x:0:0".into()),
                present: true,
            }],
        };
        let dir = tempfile::tempdir().unwrap();
        let err = restore(dir.path(), &backup, false).unwrap_err();
        assert!(err.contains("unknown document"), "{err}");
        assert!(!dir.path().join("settings.json").exists());
    }

    #[test]
    fn backup_covers_proxies_quota_limits_and_custom_prompt() {
        let proxies = r#"{"proxies":[{"id":"p1","kind":"http","url":"http://user:canary-proxy-pass@proxy.internal:3128","username":"canary-user","password":"canary-pass","relay_token":"canary-relay","enabled":true}],"provider_proxies":{"openai":"p1"},"upstream":{"enabled":true,"proxy_id":"p1"}}"#;
        let dir = data_dir_with(&[
            ("proxies.json", proxies),
            ("quota-limits.json", r#"{"providerDefaults":{},"accounts":{},"queueWaitMs":5000}"#),
            ("custom-system-prompt.txt", "be terse"),
        ]);
        let redacted = export(dir.path(), true).unwrap();
        let blob = redacted
            .files
            .iter()
            .filter_map(|f| f.json.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        for canary in ["canary-proxy-pass", "canary-user", "canary-pass", "canary-relay"] {
            assert!(!blob.contains(canary), "{canary} leaked");
        }
        assert!(blob.contains("be terse"));
        assert!(redacted.file("quota-limits.json").unwrap().present);
        let full = export(dir.path(), false).unwrap();
        let target = tempfile::tempdir().unwrap();
        restore(target.path(), &full, false).unwrap();
        for name in ["proxies.json", "quota-limits.json", "custom-system-prompt.txt"] {
            assert_eq!(
                std::fs::read_to_string(target.path().join(name)).unwrap(),
                std::fs::read_to_string(dir.path().join(name)).unwrap(),
                "{name} round trip"
            );
        }
        // Unknown entries are rejected at parse time too, not ignored.
        let upload = serde_json::json!({
            "format_version": 1, "mode": "full", "created_at_ms": 1,
            "app_version": "t",
            "files": [{"name": "mystery.json", "present": true, "json": "{}"}]
        });
        assert!(parse_upload(upload.to_string().as_bytes()).is_err());
    }

    #[test]
    fn upload_size_limit_is_enforced() {
        let huge = vec![b' '; 8 * 1024 * 1024 + 1];
        let err = parse_upload(&huge).unwrap_err();
        assert!(err.contains("over the"), "unexpected error: {err}");
    }

    #[test]
    fn snapshot_name_is_sortable_and_marks_full_backups() {
        // 2023-11-14T22:13:20Z
        let mut backup = Backup {
            format_version: FORMAT_VERSION,
            mode: "redacted".into(),
            created_at_ms: 1_700_000_000_000,
            app_version: "1.0.0".into(),
            files: vec![],
        };
        assert_eq!(
            suggested_filename(&backup),
            "omniroute-backup-20231114-221320.json"
        );
        backup.mode = "full".into();
        assert_eq!(
            suggested_filename(&backup),
            "omniroute-backup-20231114-221320-full.json"
        );
    }

    #[test]
    fn summary_reports_documents_without_bodies() {
        let dir = data_dir_with(&[("settings.json", SETTINGS_JSON), ("combos.json", "[]")]);
        let summary = export(dir.path(), false).unwrap().summary();
        let names: Vec<&str> = summary.documents.iter().map(|d| d.name.as_str()).collect();
        for tracked in TRACKED {
            assert!(
                names.contains(&tracked.name),
                "{} missing from summary",
                tracked.name
            );
        }
        assert!(summary.total_bytes > 0);
        assert_eq!(summary.mode, "full");
    }
}
