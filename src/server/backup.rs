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
//! | `model-capability-overrides.json` | capability overrides | operator model corrections |
//! | `provider-prefixes.json` | prefix registry | custom provider prefixes |
//! | `free-catalog-local.json` | free catalog | operator overrides + tombstones |
//! | `free-catalog-onboarding.json` | free catalog | onboarding provenance (which catalog provider each onboarded connection belongs to) |
//!
//! A **full** export also carries a consistent snapshot of `history.db`
//! (request history + audit, `VACUUM INTO`, base64 in the manifest): it is
//! the one piece of durable state that is not a JSON document, and losing
//! it on restore would silently erase the analytics/audit record. A
//! redacted export never carries it — history rows hold requester names
//! and client IPs, which redaction cannot mask row-wise. Restore stages
//! the snapshot as `history.db.restore-pending`; it replaces the live
//! database pre-open on the next boot, never under the running writer.
//! A complete full backup with no snapshot means the source had no
//! database, so restore stages its deletion instead of retaining this
//! host's; a complete redacted restore clears any prior staged
//! snapshot (live history is preserved), and a filtered restore
//! leaves a prior staged snapshot in place but reports it.
//!
//! Deliberately **not** included: `omniroute.toml` (a hand-authored config
//! file, not state the dashboard owns), logs, and anything the process
//! keeps only in memory. A backup restores *what the UI edits* plus, in
//! full mode, the history database; it is not a copy of the whole data
//! directory.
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
//! A restore validates every document, snapshots the current bytes of every
//! document it will replace, then writes each one through
//! [`crate::write_secret_file`] (temp file + `rename`, mode 0600). If a write
//! fails part-way, the documents already written are rolled back to their
//! snapshotted bytes (or removed, if they did not exist before), so a failed
//! restore does not leave a mixture of old and new documents. Rollback is
//! best-effort — if rolling back also fails, both errors are reported.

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
        // Config + counters + per-key overrides only. The encrypted
        // vault file (secret-redaction-vault.json) is deliberately not
        // tracked: backups must not carry stored secrets, even sealed.
        secret: true,
        text: false,
    },
    TrackedFile {
        name: "custom-system-prompt.txt",
        secret: true,
        text: true,
    },
    TrackedFile {
        name: "model-capability-overrides.json",
        secret: false,
        text: false,
    },
    TrackedFile {
        name: "provider-prefixes.json",
        secret: false,
        text: false,
    },
    TrackedFile {
        name: "model-aliases.json",
        secret: false,
        text: false,
    },
    TrackedFile {
        name: "free-catalog-local.json",
        secret: false,
        text: false,
    },
    TrackedFile {
        // Onboarding provenance: without it a restored connection
        // whose provider id is a collision fallback (`cf-free` for
        // catalog `cf`) is no longer recognised as that catalog
        // provider's, so re-adding it would create a duplicate
        // instead of updating the restored connection. Ids only, no
        // secrets.
        name: "free-catalog-onboarding.json",
        secret: false,
        text: false,
    },
    TrackedFile { name: "provider-credentials.json", secret: true, text: false, },
    TrackedFile { name: "learned-rate-limits.json", secret: false, text: false, },
    TrackedFile { name: "quota-usage.json", secret: true, text: false, },
    TrackedFile { name: "selection-affinity.json", secret: true, text: false, },
    TrackedFile { name: "opencode-free.json", secret: false, text: false, },
    TrackedFile { name: "opencode-free-budget.json", secret: false, text: false, },
    TrackedFile { name: "opencode-free-sessions.json", secret: true, text: false, },
    TrackedFile { name: "aa-quality-budget.json", secret: false, text: false, },
    TrackedFile { name: "discovered-providers.json", secret: true, text: false, },
    TrackedFile { name: "free-catalog-overlay.json", secret: false, text: false, },
    TrackedFile { name: "free-catalog-sync.json", secret: false, text: false, },
    TrackedFile { name: "free-catalog-sync-pending.json", secret: false, text: false, },
    TrackedFile { name: "model-aggregates.json", secret: false, text: false, },
    TrackedFile { name: "upstream-quota-anchors.json", secret: true, text: false, },
    TrackedFile { name: "api-keys.ever-configured", secret: false, text: true, },
];

/// Backup format version. Bumped only for a change a reader must understand.
pub const FORMAT_VERSION: u32 = 2;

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
    /// `history.db` snapshot (full exports only; absent in redacted
    /// exports, filtered exports that did not select it, installs with no
    /// database yet, and backups from older builds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_db: Option<HistoryDbBackup>,
    /// True only for an unfiltered export: `present: false` then means
    /// "absent at export time" and restore deletes the live document.
    /// Filtered/legacy backups leave absent documents untouched.
    #[serde(default)]
    pub complete: bool,
    /// Envelope problems found at parse time (unknown top-level or
    /// per-file fields a newer build wrote). Never serialised: they
    /// describe this upload, not the backup. Surfaced via omissions
    /// so inspect/dry-run warn instead of silently dropping them.
    #[serde(skip)]
    pub envelope_warnings: Vec<String>,
}

/// A `history.db` snapshot inside a full backup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryDbBackup {
    /// Snapshot bytes, base64 (standard alphabet, padded).
    pub base64: String,
    /// Decoded byte length, checked against the payload on restore.
    pub bytes: usize,
    /// Row counts at snapshot time, checked on restore.
    pub history_rows: u64,
    pub audit_rows: u64,
}

/// Pseudo-document name selecting the history snapshot in a filtered
/// export (`documents=history.db`); not a tracked JSON document.
pub const HISTORY_DB_DOCUMENT: &str = "history.db";

/// Provenance of one tracked document in a backup. The three
/// states are distinct instructions and must never be conflated:
/// `Missing` (no entry: older/filtered backup, restore leaves the
/// live document untouched), `Absent` (`present: false`, no
/// content: the source had no such document; a complete restore
/// deletes the live one, subject to credential preservation), and
/// `Present` (`present: true` with content: restore writes it,
/// subject to the same preservation). Any other combination
/// (`present: false` carrying content, `present: true` without) is
/// inconsistent provenance and is refused, never laundered into a
/// neighbouring state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentState {
    Missing,
    Absent,
    Present,
}

/// What a restore does with `history.db` and any previously staged
/// `history.db.restore-pending`. Computed in one place from
/// (snapshot carried, complete, effectively-redacted) so preview,
/// dry-run and the real restore can never disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryAction {
    /// Stage the carried snapshot for the next boot.
    StageSnapshot,
    /// Complete full backup, no snapshot: the source had no
    /// database, so stage its deletion.
    StageDeletion,
    /// Complete redacted backup: live history is preserved, so a
    /// previously staged snapshot is cleared.
    ClearPending,
    /// Filtered backup that did not select history: a previously
    /// staged snapshot stays pending.
    RetainPending,
}

impl HistoryAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            HistoryAction::StageSnapshot => "stage_snapshot",
            HistoryAction::StageDeletion => "stage_deletion",
            HistoryAction::ClearPending => "clear_pending",
            HistoryAction::RetainPending => "retain_pending",
        }
    }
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

    /// Documents carry masked placeholders, whatever `mode` claims.
    /// A redacted backup with `mode` flipped to `"full"` is still
    /// redacted in every way that matters.
    pub fn carries_masked_secrets(&self) -> bool {
        self.files.iter().any(|f| {
            f.present
                && f.json
                    .as_deref()
                    .is_some_and(document_carries_masked_secret)
        })
    }

    /// Redacted by declaration or by content. This is the one
    /// computation every gate uses: declared `mode` alone is
    /// attacker-controlled text in an uploaded file, so a
    /// mode-flipped backup must be redacted everywhere (selective
    /// restore, snapshot download, filename, history), not only
    /// where someone remembered to check content too.
    pub fn effectively_redacted(&self) -> bool {
        self.is_redacted() || self.carries_masked_secrets()
    }

    /// Provenance state of one tracked document (see
    /// [`DocumentState`]).
    pub fn document_state(&self, name: &str) -> DocumentState {
        match self.file(name) {
            None => DocumentState::Missing,
            Some(entry) if entry.present => DocumentState::Present,
            Some(_) => DocumentState::Absent,
        }
    }

    /// The history fate of a restore of this backup.
    pub fn history_action(&self) -> HistoryAction {
        if self.history_db.is_some() {
            HistoryAction::StageSnapshot
        } else if self.complete && !self.effectively_redacted() {
            HistoryAction::StageDeletion
        } else if self.complete {
            HistoryAction::ClearPending
        } else {
            HistoryAction::RetainPending
        }
    }

    /// A restore will stage a history change for the next boot: a
    /// carried snapshot, or (complete full backup with no snapshot:
    /// the source had no database) a staged deletion.
    pub fn history_change_pending_restart(&self) -> bool {
        matches!(
            self.history_action(),
            HistoryAction::StageSnapshot | HistoryAction::StageDeletion
        )
    }

    /// What this backup does not carry, for inspect/preview surfaces.
    /// `complete: true` only means every tracked document was
    /// considered; a redacted complete backup still omits the
    /// history/audit database and masks every credential, and saying
    /// so next to the flag keeps it from reading as full fidelity.
    pub fn omissions(&self) -> Vec<String> {
        let mut out = Vec::new();
        let redacted = self.effectively_redacted();
        if redacted && !self.is_redacted() {
            out.push(
                "mode says \"full\" but documents carry masked credential placeholders; treated as a redacted backup (live credentials preserved, placeholders never installed)"
                    .to_string(),
            );
        }
        if redacted {
            out.push(
                "credentials are masked (redacted mode); restored secrets must be re-entered"
                    .to_string(),
            );
            if self.history_db.is_some() {
                out.push(
                    "history.db snapshot carried by a redacted/masked backup: restore will REFUSE it"
                        .to_string(),
                );
            } else {
                out.push(
                    "history.db omitted: request history and audit are never carried by a redacted backup; live history is preserved"
                        .to_string(),
                );
            }
        } else if self.history_db.is_none() {
            if self.complete {
                out.push(
                    "history.db absent in a complete full backup (the source had no database): live request history and audit will be DELETED on the next restart"
                        .to_string(),
                );
            } else {
                out.push(
                    "history.db not included: request history and audit will not be restored"
                        .to_string(),
                );
            }
        }
        if !self.complete {
            out.push(
                "filtered export: documents not listed are left untouched on restore"
                    .to_string(),
            );
        }
        // present:false is not an omission, it is an instruction: a
        // complete restore deletes those live documents. Name them
        // here so inspect/dry-run can never hide a deletion (Eli B8).
        let absent: Vec<&str> = self
            .files
            .iter()
            .filter(|f| !f.present)
            .map(|f| f.name.as_str())
            .collect();
        if !absent.is_empty() {
            if self.complete {
                let (credentials, deletable): (Vec<&str>, Vec<&str>) = absent
                    .iter()
                    .partition(|name| CREDENTIAL_DOCUMENTS.contains(name));
                if redacted {
                    if !deletable.is_empty() {
                        out.push(format!(
                            "documents recorded absent at export (present:false) will be DELETED on restore: {}",
                            deletable.join(", ")
                        ));
                    }
                    if !credentials.is_empty() {
                        out.push(format!(
                            "credential documents recorded absent (present:false) are preserved, never deleted, by a redacted restore: {}",
                            credentials.join(", ")
                        ));
                    }
                } else {
                    out.push(format!(
                        "documents recorded absent at export (present:false) will be DELETED on restore: {}",
                        absent.join(", ")
                    ));
                }
            } else {
                out.push(format!(
                    "documents recorded absent at export (present:false) are left untouched by this filtered restore: {}",
                    absent.join(", ")
                ));
            }
        }
        if redacted {
            let carried: Vec<&str> = self
                .files
                .iter()
                .filter(|f| f.present && CREDENTIAL_DOCUMENTS.contains(&f.name.as_str()))
                .map(|f| f.name.as_str())
                .collect();
            if !carried.is_empty() {
                out.push(format!(
                    "credential documents in a redacted backup are preserved, never overwritten, on restore (placeholders are not installed): {}",
                    carried.join(", ")
                ));
            }
        }
        // Lossy load-time migrations a restore will apply, disclosed
        // before the operator confirms (Eli B6).
        if let Some(settings) = self
            .file("settings.json")
            .and_then(|f| f.json.as_deref())
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        {
            if let Some(locale) = settings
                .pointer("/ui/locale")
                .and_then(|v| v.as_str())
            {
                if locale != "en" {
                    out.push(format!(
                        "settings.json ui.locale \"{locale}\" will be migrated to \"en\" on restore (English-only dashboard)"
                    ));
                }
            }
            if let Some(strategy) = settings
                .pointer("/proxy_defaults/default_strategy")
                .and_then(|v| v.as_str())
            {
                if let Some(canonical) =
                    crate::router::combo::legacy_strategy_migration(strategy)
                {
                    out.push(format!(
                        "settings.json default_strategy \"{strategy}\" will be migrated to \"{canonical}\" on restore"
                    ));
                } else if !crate::router::combo::is_known_strategy(strategy) {
                    out.push(format!(
                        "settings.json default_strategy \"{strategy}\" is unknown; it will be migrated to \"priority\" on restore (the same fallback loading applies)"
                    ));
                }
            }
            if let Some(presets) = settings
                .pointer("/ui/compression_presets")
                .and_then(|v| v.as_array())
            {
                // Same rename restore applies, computed on clones
                // so preview and restore cannot drift.
                let mut names: Vec<String> = presets
                    .iter()
                    .filter_map(|preset| {
                        preset.get("name").and_then(|n| n.as_str()).map(str::to_string)
                    })
                    .collect();
                let mut name_refs: Vec<&mut String> =
                    names.iter_mut().collect();
                for (old, new) in
                    crate::server::settings::rename_stored_builtin_presets(
                        &mut name_refs,
                    )
                {
                    out.push(format!(
                        "settings.json custom compression preset \"{old}\" will be renamed to \"{new}\" on restore (built-in preset name)"
                    ));
                }
            }
        }
        let missing: Vec<&str> = TRACKED
            .iter()
            .filter(|tracked| self.file(tracked.name).is_none())
            .map(|tracked| tracked.name)
            .collect();
        if !missing.is_empty() {
            out.push(format!(
                "documents not carried by this backup (older format or filtered): {}; restore leaves them untouched",
                missing.join(", ")
            ));
        }
        out.push(
            "cache snapshots not carried: model-catalog.json, aa-quality.json (re-fetched; restore does not delete them)"
                .to_string(),
        );
        out.push(
            "never exported: dashboard-sessions.json (live sessions), secret-redaction-vault.json (sealed secrets), omniroute.toml and .env (operator config/secrets), backups and quarantine files"
                .to_string(),
        );
        out.push(
            "history/audit JSONL files are not carried: history/*.jsonl, audit/*.jsonl, history-jsonl-backup/ and audit-jsonl-backup/ stay on this host; only a history.db snapshot travels in a full backup"
                .to_string(),
        );
        out.push(
            "lrc-dumps/ compression dump files are not carried (opt-in debug dumps; may contain prompt text, restore does not delete them)"
                .to_string(),
        );
        out.extend(self.envelope_warnings.iter().cloned());
        if self.created_at_ms == 0 {
            out.push(
                "backup created_at_ms is 0; its provenance timestamp is missing".to_string()
            );
        }
        let current_major: u64 = crate::VERSION
            .split('.')
            .next()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let backup_major: Option<u64> = self
            .app_version
            .split(['.', '+', '-'])
            .next()
            .and_then(|v| v.parse().ok());
        if backup_major.is_some_and(|major| major > current_major) {
            out.push(format!(
                "backup app_version {} is newer than this build {}; documents are validated before restore, unknown documents are refused",
                self.app_version,
                crate::VERSION_LONG
            ));
        }
        let now = crate::server::security::now_ms();
        if self.created_at_ms > now + 86_400_000 {
            out.push(format!(
                "backup created_at_ms {} is in the future relative to this host; treat its provenance with care",
                self.created_at_ms
            ));
        }
        out
    }

    /// Header + entry provenance: supported format version, known
    /// declared mode, no unknown/duplicate documents, and
    /// present/absent agreeing with content. Every surface that
    /// lists, narrows, copies or restores a backup runs this, so a
    /// provenance-invalid snapshot is named invalid everywhere
    /// instead of valid in the list and refused at restore.
    pub fn check_provenance(&self) -> Result<(), String> {
        if self.format_version == 0 || self.format_version > FORMAT_VERSION {
            return Err(format!(
                "unsupported backup format version {} (this build reads 1..={FORMAT_VERSION})",
                self.format_version
            ));
        }
        if self.mode != "redacted" && self.mode != "full" {
            return Err(format!("unknown backup mode \"{}\"", self.mode));
        }
        reject_unknown_entries(self)
    }

    /// This backup narrowed to the named documents, server-side: an
    /// unselected document (secret-bearing or not) and an unselected
    /// `history.db` snapshot are dropped before the response is built, so
    /// they never ride along to be filtered out by the client. Selecting
    /// `history.db` is the only way it survives the filter. Unknown or
    /// empty selections are caller errors, matching [`export_filtered`].
    pub fn filtered(&self, documents: &[String]) -> Result<Backup, String> {
        // Selective narrowing must not launder provenance: an
        // unknown mode or future format stays refused even when
        // the selection itself is well-formed (a filtered download
        // of an unknown-mode snapshot used to serve it as-is).
        self.check_provenance()?;
        if documents.is_empty() {
            return Err("documents filter must name at least one document".to_string());
        }
        for name in documents {
            if name != HISTORY_DB_DOCUMENT && !TRACKED.iter().any(|t| t.name == name) {
                return Err(format!("unknown document \"{name}\" in documents filter"));
            }
        }
        reject_unknown_entries(self)?;
        // Effectively, not declared: selecting only `history.db`
        // from a mode-flipped backup used to drop every masked
        // document that proved it redacted and install the snapshot
        // as a full restore.
        if self.effectively_redacted()
            && documents.iter().any(|name| name == HISTORY_DB_DOCUMENT)
        {
            return Err(
                "history.db cannot be included in a redacted export (history rows \
                 carry requester names and client IPs); use a full export"
                    .to_string(),
            );
        }
        let mut narrowed = self.clone();
        narrowed.complete = false;
        // Provenance travels with the narrowing: if the source was
        // effectively redacted, the selection is redacted even when
        // the masked documents that proved it were not selected
        // (selecting only an unmasked credential document out of a
        // masked backup must not launder it into a full restore).
        if self.effectively_redacted() {
            narrowed.mode = "redacted".to_string();
        }
        narrowed
            .files
            .retain(|file| documents.iter().any(|name| name == &file.name));
        if !documents.iter().any(|name| name == HISTORY_DB_DOCUMENT) {
            narrowed.history_db = None;
        }
        Ok(narrowed)
    }
}

/// Read every tracked document from `data_dir` into a [`Backup`].
///
/// `redacted` masks the credential-bearing fields of the secret documents. A
/// file that does not exist is recorded as absent rather than omitted, so a
/// restore onto a fresh deployment can tell "empty" from "not tracked".
pub fn export(data_dir: &Path, redacted: bool) -> Result<Backup, String> {
    export_filtered(data_dir, redacted, None)
}

/// Canonical tracked name for the OpenCode session memo document. The
/// on-disk file may be renamed by `session_memo_file` config; the
/// backup always carries it under this name so a restore onto a host
/// with a different custom name still lands in that host's file.
pub const SESSION_DOCUMENT: &str = "opencode-free-sessions.json";

/// Documents that carry live credentials. A redacted restore never
/// writes or deletes these: placeholders must not overwrite live
/// credentials, and `present: false` in a redacted (shareable) backup
/// must not delete them either. They restore only from a full backup.
/// Other secret-flagged documents (settings, prompt, usage state)
/// still restore from redacted backups with placeholders neutralised.
const CREDENTIAL_DOCUMENTS: &[&str] = &[
    "provider-connections.json",
    "provider-connection-extras.json",
    "api-keys.json",
    "dashboard-auth.json",
    "proxies.json",
    "provider-credentials.json",
    SESSION_DOCUMENT,
];

/// Every secret-flagged tracked document name, for summary /
/// snapshot surfaces that must name the set without hardcoding it.
pub fn secret_document_names() -> Vec<String> {
    TRACKED
        .iter()
        .filter(|t| t.secret)
        .map(|t| t.name.to_string())
        .collect()
}

/// Gate between a restore (plus its in-memory reload) and the
/// debounced stale writers (model aggregates, quota anchors): a saver
/// that snapshotted pre-restore state must not land its write after
/// the restore + reload and resurrect stale counters. The restore
/// handler holds the gate across restore + reload; savers try-lock
/// and skip (marking dirty) while it is held, then snapshot the
/// reloaded state on their next save.
///
/// Reentrant per thread: the restore handler itself must flush
/// dirty counters into the pre-restore snapshot while holding the
/// gate (an unflushed snapshot makes undo roll spend/quota back),
/// and every flush saver takes this same gate — a plain Mutex
/// deadlocked that flush, and flushing before acquiring the gate
/// left a window for a touch to dirty counters after the flush.
/// Reentrancy only ever helps the thread that already owns the
/// gated section; other threads still block/skip exactly as
/// before. Poison is recovered on both forms: a panicking restore
/// must not leave every try-lock saver skipping forever.
pub(crate) struct RestoreWriterGuard {
    inner: Option<std::sync::MutexGuard<'static, ()>>,
}

impl Drop for RestoreWriterGuard {
    fn drop(&mut self) {
        RESTORE_GATE_DEPTH.with(|depth| {
            depth.set(depth.get().saturating_sub(1));
        });
        drop(self.inner.take());
    }
}

thread_local! {
    static RESTORE_GATE_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn restore_writer_gate() -> RestoreWriterGuard {
    if RESTORE_GATE_DEPTH.with(|depth| depth.get()) > 0 {
        RESTORE_GATE_DEPTH.with(|depth| depth.set(depth.get() + 1));
        return RestoreWriterGuard { inner: None };
    }
    let guard = restore_gate().lock().unwrap_or_else(|e| e.into_inner());
    RESTORE_GATE_DEPTH.with(|depth| depth.set(1));
    RestoreWriterGuard {
        inner: Some(guard),
    }
}

/// Non-blocking form for debounced savers on request paths.
pub(crate) fn try_restore_writer_gate() -> Option<RestoreWriterGuard> {
    if RESTORE_GATE_DEPTH.with(|depth| depth.get()) > 0 {
        RESTORE_GATE_DEPTH.with(|depth| depth.set(depth.get() + 1));
        return Some(RestoreWriterGuard { inner: None });
    }
    match restore_gate().try_lock() {
        Ok(guard) => {
            RESTORE_GATE_DEPTH.with(|depth| depth.set(1));
            Some(RestoreWriterGuard {
                inner: Some(guard),
            })
        }
        Err(std::sync::TryLockError::Poisoned(e)) => {
            RESTORE_GATE_DEPTH.with(|depth| depth.set(1));
            Some(RestoreWriterGuard {
                inner: Some(e.into_inner()),
            })
        }
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// Is a restore gated section in flight (held by this thread or
/// another)? For writers that must skip even when the holder is
/// the calling thread itself (the auth KDF upgrade: the restore
/// thread verifying a password must not rewrite the record the
/// restore is replacing).
pub(crate) fn restore_writer_gate_held() -> bool {
    if RESTORE_GATE_DEPTH.with(|depth| depth.get()) > 0 {
        return true;
    }
    match restore_gate().try_lock() {
        Ok(_guard) => false,
        Err(std::sync::TryLockError::Poisoned(_)) => false,
        Err(std::sync::TryLockError::WouldBlock) => true,
    }
}

/// Held by a *different* thread (this thread's reentrant depth
/// does not count). For writers whose own gated section is the
/// legitimate flush path (pre-restore quota flush, vault seal
/// inside a composite the caller owns) but which must skip
/// while another thread's restore owns the state.
pub(crate) fn restore_writer_gate_held_by_other() -> bool {
    if RESTORE_GATE_DEPTH.with(|depth| depth.get()) > 0 {
        return false;
    }
    restore_writer_gate_held()
}

fn restore_gate() -> &'static std::sync::Mutex<()> {
    static GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    &GATE
}

/// Serializes tests that hold the process-global restore gate, so
/// one test's gated section cannot land inside another's
/// post-release asserts. Take this before the gate, hold both for
/// the whole test; never the reverse order.
#[cfg(test)]
pub(crate) fn restore_gate_test_serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Host auth state a preview/restore warning must be truthful
/// about (Eli BLOCK6 B1): what login falls back to when a
/// complete restore deletes `dashboard-auth.json` depends on
/// this host, not just the backup — an `OMNIROUTE_ADMIN_PASSWORD`
/// pin re-applies immediately, and a quarantined corrupt record
/// beside the deleted file keeps login locked. Neither is the
/// CHANGEME fallback the warning used to claim unconditionally.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostAuthState {
    pub env_pinned: bool,
    pub quarantine_marker: bool,
}

impl HostAuthState {
    pub fn for_data_dir(data_dir: &Path, env_pinned: bool) -> Self {
        let quarantine_marker = std::fs::read_dir(data_dir)
            .map(|entries| {
                entries.flatten().any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("dashboard-auth.json.corrupt-")
                })
            })
            .unwrap_or(false);
        Self {
            env_pinned,
            quarantine_marker,
        }
    }
}

/// Files a backup never carries and the session memo must never
/// alias: live sessions, sealed secrets, the history database and
/// its staged restore, operator config/secrets, the pidfile, and
/// re-fetchable cache snapshots. The hardlink-identity check below
/// covers this whole list — it used to cover only three of them,
/// so a memo hardlinked to `history.db.restore-pending` or
/// `omniroute.toml` passed.
const NEVER_EXPORTED: &[&str] = &[
    "dashboard-sessions.json",
    "secret-redaction-vault.json",
    "history.db",
    "history.db.restore-pending",
    "omniroute.toml",
    ".env",
    "omniroute.pid",
    ".omniroute.lock",
    "model-catalog.json",
    "aa-quality.json",
];

/// Resolve the session memo path for export/restore and for the
/// memo writer itself. A custom name
/// that collides with another tracked document (or a never-export
/// file) would let the session writer clobber that document, so it
/// is refused here rather than backed up/restored over it.
pub(crate) fn session_document_path(data_dir: &Path, session_file: Option<&str>,) -> Result<std::path::PathBuf, String> {
    let name = session_file.map(str::trim).filter(|n| !n.is_empty());
    // The default/canonical name gets the same filesystem checks as
    // a custom one: `opencode-free-sessions.json` planted as a
    // symlink (or hardlink) to `settings.json` / `history.db` used
    // to return early here, so export read the target as the memo
    // and restore/memo-writes clobbered it through the alias.
    if name.is_none() || name == Some(SESSION_DOCUMENT) {
        let path = data_dir.join(SESSION_DOCUMENT);
        check_memo_filesystem_alias(data_dir, &path, SESSION_DOCUMENT, true)?;
        return Ok(path);
    }
    let name = name.unwrap();
    // Name-only collision checks miss the forms that actually reach a
    // tracked document: `sub/../settings.json`, a symlink (file or
    // parent component) pointing at one, a hardlink to one, and
    // case/trailing-dot spellings on case-insensitive filesystems.
    // Resolve the shape, then the filesystem, and refuse any of them.
    let refuse = |why: &str| {
        format!(
            "custom session_memo_file '{name}' {why}; refusing backup/restore over it"
        )
    };
    // Colon is the Windows alternate-data-stream spelling
    // (`settings.json::$DATA` writes inside settings.json), and
    // `<>"|?*` are invalid there; none of them can name a memo
    // file this check can resolve on every filesystem.
    if name.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
        || name.chars().any(|c| c.is_control())
    {
        return Err(refuse("contains a separator, stream, or invalid character this check cannot resolve",));
    }
    let rel = Path::new(name);
    if rel.is_absolute() {
        return Err(refuse("is an absolute path outside the data directory"));
    }
    let mut components: Vec<String> = Vec::new();
    for component in rel.components() {
        use std::path::Component;
        match component {
            Component::Normal(part) => components.push(part.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(refuse("escapes the data directory with '..'"));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(refuse("is an absolute path outside the data directory"));
            }
        }
    }
    let Some(base) = components.last() else {
        return Err(refuse("does not name a file"));
    };
    if base.ends_with('.') || base.ends_with(' ') {
        return Err(refuse("ends with a dot or space (a tracked-document spelling on some filesystems)",));
    }
    // Reserved Windows device names (`CON.json` is the console,
    // `nul` the null device) in any component, stem before the
    // first dot.
    if components.iter().any(|part| {
        let lower = part.to_ascii_lowercase();
        matches!(
            lower.split('.').next().unwrap_or(""),
            "con" | "prn" | "aux" | "nul"
                | "com1" | "com2" | "com3" | "com4" | "com5" | "com6" | "com7" | "com8" | "com9"
                | "lpt1" | "lpt2" | "lpt3" | "lpt4" | "lpt5" | "lpt6" | "lpt7" | "lpt8" | "lpt9"
        )
    }) {
        return Err(refuse("is a reserved device name on some filesystems"));
    }
    if components.len() > 1
        && components[..components.len() - 1].iter().any(|part| {
            matches!(
                part.to_ascii_lowercase().as_str(),
                "backups" | "history" | "audit" | "lrc-dumps" | "history-jsonl-backup"
                    | "audit-jsonl-backup"
            )
        })
    {
        return Err(refuse("lives inside a backup/history directory"));
    }
    let base_lower = base.to_ascii_lowercase();
    let collides = TRACKED.iter().any(|t| t.name == base_lower)
        || NEVER_EXPORTED.contains(&base_lower.as_str())
        || base_lower.starts_with("history.db.")
        || base_lower.contains(".corrupt-");
    if collides {
        return Err(format!(
            "custom session_memo_file '{name}' collides with tracked document '{base}'; refusing backup/restore over it"
        ));
    }
    let mut path = data_dir.to_path_buf();
    for component in &components {
        path.push(component);
        if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(refuse("resolves through a symlink"));
        }
    }
    check_memo_filesystem_alias(data_dir, &path, name, false)?;
    Ok(path)
}

/// Filesystem alias checks for a resolved memo path, shared by the
/// default and custom names: the final component must not be a
/// symlink, its canonical location must stay inside the canonical
/// data directory (bind mount / junction escape), and it must not
/// be the same file (hardlink) as any tracked or never-exported
/// document. `is_default` exempts the memo document itself from
/// the identity list — it legitimately *is* that document.
fn check_memo_filesystem_alias(
    data_dir: &Path,
    path: &Path,
    display_name: &str,
    is_default: bool,
) -> Result<(), String> {
    let refuse = |why: &str| {
        format!(
            "session memo file '{display_name}' {why}; refusing backup/restore over it"
        )
    };
    if std::fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.file_type().is_symlink())
    {
        return Err(refuse("is a symlink"));
    }
    // Canonical containment: canonicalize the nearest existing
    // ancestor (the file itself when present) and require it under
    // the canonical data directory. A symlinked component is
    // already refused above; this catches bind mounts and other
    // aliases with no symlink to see.
    if let Ok(canonical_dir) = std::fs::canonicalize(data_dir) {
        let mut ancestor = path;
        loop {
            match std::fs::canonicalize(ancestor) {
                Ok(canonical) => {
                    if !canonical.starts_with(&canonical_dir) {
                        return Err(refuse(
                            "resolves outside the data directory"
                        ));
                    }
                    break;
                }
                Err(_) => match ancestor.parent() {
                    Some(parent) if parent != ancestor => ancestor = parent,
                    _ => break,
                },
            }
        }
    }
    // Hardlink alias: canonical paths do NOT catch it (two names
    // for one inode canonicalize to their own spellings), so
    // compare file identity (device + inode). A candidate that
    // does not exist yet aliases nothing.
    let protected = TRACKED
        .iter()
        .map(|t| t.name)
        .filter(|name| !(is_default && *name == SESSION_DOCUMENT))
        .chain(NEVER_EXPORTED.iter().copied());
    for protected_name in protected {
        if same_file_identity(path, &data_dir.join(protected_name)) {
            return Err(format!(
                "session memo file '{display_name}' is the same file as tracked document '{protected_name}'; refusing backup/restore over it"
            ));
        }
    }
    Ok(())
}

/// True when both paths name the same file, however they are spelled:
/// a hardlink alias has a different name but the same device + inode.
/// Either path missing (or unreadable metadata) means no alias.
#[cfg(unix)]
fn same_file_identity(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

/// Non-Unix fallback: `std` exposes no portable inode, so canonical
/// equality is what remains (bind-mount/junction aliases; symlinks
/// are already refused component-wise above). A hardlink alias is
/// not detected here — the tracked-name and symlink checks still are.
#[cfg(not(unix))]
fn same_file_identity(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

pub fn export_with_session_file(
    data_dir: &Path,
    redacted: bool,
    session_file: Option<&str>,
) -> Result<Backup, String> {
    export_filtered_with_session_file(data_dir, redacted, None, session_file)
}

/// Like [`export`], but only the named documents are read at all.
///
/// `documents` is the server-side filter behind
/// `GET /v1/backup/export?documents=settings.json,combos.json`: an unselected
/// secret-bearing document never leaves the data directory, instead of being
/// transferred to the browser and dropped there. `None` exports every tracked
/// document; a selection must name at least one known document. The result
/// carries only the selected entries — a restore treats the missing ones as
/// "leave untouched", exactly like a backup from an older build.
fn backup_io_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn export_filtered(
    data_dir: &Path,
    redacted: bool,
    documents: Option<&[String]>,
) -> Result<Backup, String> {
    export_filtered_with_session_file(data_dir, redacted, documents, None)
}

pub fn export_filtered_with_session_file(
    data_dir: &Path,
    redacted: bool,
    documents: Option<&[String]>,
    session_file: Option<&str>,
) -> Result<Backup, String> {
    let _io_guard = backup_io_lock();
    let want_history_db = match documents {
        None => true,
        Some(names) => names.iter().any(|n| n == HISTORY_DB_DOCUMENT),
    };
    if want_history_db && redacted && documents.is_some() {
        return Err(
            "history.db cannot be included in a redacted export (history rows              carry requester names and client IPs); use a full export"
                .to_string(),
        );
    }
    let selected: Vec<&TrackedFile> = match documents {
        None => TRACKED.iter().collect(),
        Some(names) => {
            if names.is_empty() {
                return Err(
                    "documents filter must name at least one document".to_string()
                );
            }
            for name in names {
                if name != HISTORY_DB_DOCUMENT
                    && !TRACKED.iter().any(|t| t.name == name)
                {
                    return Err(format!("unknown document \"{name}\" in documents filter"));
                }
            }
            // Tracked order, duplicates collapsed: the file layout stays
            // stable whatever order the caller listed names in.
            TRACKED
                .iter()
                .filter(|t| names.iter().any(|n| n == t.name))
                .collect()
        }
    };
    let session_path = session_document_path(data_dir, session_file)?;
    // Seed known session ids from the session document on disk,
    // not only live memory: a memo id the process no longer holds
    // (stale file, another host's snapshot, a filtered export that
    // does not select the memo) still must not ride out embedded
    // in another document's string. The memo is read for masking
    // only; unselected, it is never exported. Unreadable or
    // unparseable memo = cannot seed = refuse the redacted export.
    let _known_sessions = if redacted {
        let seeded = match crate::read_regular_file_to_string(&session_path) {
            Ok(text) => extract_session_ids(&text).map_err(|e|
                format!("refusing redacted export: cannot seed session ids: {e}"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                return Err(format!(
                    "refusing redacted export: session document could not be read ({e})"
                ))
            }
        };
        Some(KnownSessionIdsGuard::install_with(seeded))
    } else {
        None
    };
    // Known-value backstop (Pedro simplify): seed every credential
    // value the secret documents on disk carry, selected or not,
    // so a plain-shaped key copied bare into another document's
    // note masks exact even though no scheme/assignment shape
    // proves it. Read for masking only; unselected secret
    // documents are never exported. Unreadable or unparseable
    // secret document = cannot seed = refuse the redacted export,
    // same fail-closed rule as the session memo above.
    let _known_credentials = if redacted {
        let mut values = Vec::new();
        for tracked in TRACKED.iter().filter(|t| t.secret && !t.text) {
            let path = if tracked.name == SESSION_DOCUMENT {
                session_path.clone()
            } else {
                data_dir.join(tracked.name)
            };
            match crate::read_regular_file_to_string(&path) {
                Ok(text) => values.extend(
                    collect_known_credential_values(tracked.name, &text)
                        .map_err(|e| {
                            format!(
                                "refusing redacted export: cannot seed \
                                 known credential values: {e}"
                            )
                        })?,
                ),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(format!(
                        "refusing redacted export: {} could not be read \
                         ({e}); cannot seed known credential values",
                        tracked.name
                    ))
                }
            }
        }
        Some(KnownCredentialValuesGuard::install(values))
    } else {
        None
    };
    let mut files = Vec::with_capacity(selected.len());
    for tracked in selected {
        let path = if tracked.name == SESSION_DOCUMENT {
            session_path.clone()
        } else {
            data_dir.join(tracked.name)
        };
        let json = match crate::read_regular_file_to_string(&path) {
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
            Some(text) if redacted && !tracked.secret && !tracked.text => { BackupFile {
                // Non-secret documents can still carry unknown/future
                // credential-shaped fields or secret-bearing URLs.
                name: tracked.name.to_string(),
                json: Some({
                    let mut value: serde_json::Value = serde_json::from_str(&text)
                        .map_err(|e| format!("{} is not valid JSON ({e}); refusing to export a broken backup", tracked.name))?;
                    redact_credential_shaped(&mut value);
                    finish_redaction(&value)?
                }),
                present: true,
            }
            }
            Some(text) if redacted && tracked.secret => { BackupFile {
                name: tracked.name.to_string(),
                json: Some(redact_document(tracked.name, &text).map_err(|e| {
                    format!(
                        "refusing redacted export of {}: {e}",
                        tracked.name
                    )
                })?),
                present: true,
            }
            }
            Some(text) if redacted && tracked.text => BackupFile {
                // Non-secret text document: no structure to walk,
                // but a known credential value copied into it
                // still masks exact.
                name: tracked.name.to_string(),
                json: Some(mask_known_credential_values(&text)),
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

    // Full exports snapshot history.db; redacted exports never carry it.
    let history_db = if want_history_db && !redacted {
        match crate::history::snapshot_history_db(data_dir)? {
            Some(bytes) => {
                let (history_rows, audit_rows) =
                    crate::history::validate_history_db_bytes(&bytes)
                        .map_err(|e| format!("refusing export: {e}"))?;
                use base64::Engine;
                Some(HistoryDbBackup {
                    bytes: bytes.len(),
                    base64: base64::engine::general_purpose::STANDARD
                        .encode(&bytes),
                    history_rows,
                    audit_rows,
                })
            }
            None => None,
        }
    } else {
        None
    };

    Ok(Backup {
        format_version: FORMAT_VERSION,
        mode: if redacted { "redacted" } else { "full" }.to_string(),
        created_at_ms: crate::server::security::now_ms(),
        app_version: crate::VERSION_LONG.to_string(),
        files,
        history_db,
        complete: documents.is_none(),
        envelope_warnings: Vec::new(),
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
        "secret-redaction.json" => {
            let mut value = parse_redactable(text)?;
            redact_credential_shaped(&mut value);
            finish_redaction(&value)
        }
        "custom-system-prompt.txt" => Ok("[redacted]".to_string()),
        "opencode-free-sessions.json" => redact_opencode_sessions(text),
        "selection-affinity.json" => redact_selection_affinity(text),
        "provider-credentials.json"
        | "quota-usage.json"
        | "discovered-providers.json"
        | "upstream-quota-anchors.json" => {
            let mut value = parse_redactable(text)?;
            redact_credential_shaped(&mut value);
            finish_redaction(&value)
        }
        other => Err(format!("no redactor for tracked file {other}")),
    }
}

/// Dedicated redactor for the OpenCode session memo. The generic
/// credential-shaped walk misses this shape entirely: session ids
/// live as `memo.<hash>.session`, as bare strings in `warm.<lane>[]`,
/// and as *keys* of `warm_refusals.<lane>` — none credential-shaped,
/// so a redacted export used to carry live warm session ids verbatim
/// (Eli blocker 4). Every session id is stripped to its mask, memo
/// seed hashes are masked too (they identify a conversation), and
/// unknown/future fields still get the generic walk. Fail closed on
/// any misshapen known field.
fn redact_opencode_sessions(text: &str) -> Result<String, String> {
    let mut value = parse_redactable(text)?;
    let object = value.as_object_mut().ok_or_else(|| {
        "opencode sessions document is not an object; cannot redact safely".to_string()
    })?;
    if let Some(memo) = object.get_mut("memo") {
        let memo = memo.as_object_mut().ok_or_else(|| {
            "opencode sessions memo is not an object; cannot redact safely".to_string()
        })?;
        let mut masked = serde_json::Map::new();
        for (seed_hash, entry) in memo.iter_mut() {
            let entry = entry.as_object_mut().ok_or_else(|| {
                "opencode sessions memo entry is not an object; cannot redact safely".to_string()
            })?;
            mask_string_field(entry, "session")?;
            masked.insert(mask(seed_hash), serde_json::Value::Object(entry.clone()));
        }
        *memo = masked;
    }
    if let Some(warm) = object.get_mut("warm") {
        let warm = warm.as_object_mut().ok_or_else(|| {
            "opencode sessions warm is not an object; cannot redact safely".to_string()
        })?;
        for (_, ids) in warm.iter_mut() {
            let ids = ids.as_array_mut().ok_or_else(|| {
                "opencode sessions warm lane is not an array; cannot redact safely".to_string()
            })?;
            for id in ids.iter_mut() {
                match id {
                    serde_json::Value::String(raw) => *id = serde_json::json!(mask(raw)),
                    _ => {
                        return Err(
                            "opencode sessions warm id is not a string; cannot redact safely"
                                .to_string(),
                        )
                    }
                }
            }
        }
    }
    if let Some(refusals) = object.get_mut("warm_refusals") {
        let refusals = refusals.as_object_mut().ok_or_else(|| {
            "opencode sessions warm_refusals is not an object; cannot redact safely".to_string()
        })?;
        for (_, lane) in refusals.iter_mut() {
            let lane = lane.as_object_mut().ok_or_else(|| {
                "opencode sessions warm_refusals lane is not an object; cannot redact safely"
                    .to_string()
            })?;
            let masked: serde_json::Map<String, serde_json::Value> = lane
                .iter()
                .map(|(id, count)| (mask(id), count.clone()))
                .collect();
            *lane = masked;
        }
    }
    redact_credential_shaped(&mut value);
    finish_redaction(&value)
}

/// Numeric counters of the selection-affinity stats block. Their
/// names end in `_tokens`, so the generic credential walk masks
/// them as numeric credentials (`cold_ingest_tokens: "****"`),
/// restore then nulls the placeholder, and the strict u64
/// validator refuses the whole redacted backup. They are counts,
/// not credentials: the dedicated redactor below keeps them
/// numeric and the restore sanitizer repairs legacy masked ones.
const SELECTION_AFFINITY_STATS_COUNTERS: &[&str] = &[
    "selections",
    "affinity_hits",
    "affinity_group_hits",
    "new_conversations",
    "affinity_broken",
    "affinity_capped",
    "combo_selections",
    "combo_affinity_hits",
    "combo_affinity_capped",
    "combo_affinity_broken",
    "spreads",
    "cold_ingest_tokens",
    "est_cache_saved_tokens",
];

/// Rename secret/session-shaped object keys, mirroring the
/// generic walk in `redact_credential_shaped`. The dedicated
/// redactor below walks unknown field *values* directly, so
/// without this their *names* (and `reason_counts` keys, which
/// are kept verbatim as counters) would ride out unrenamed.
fn rename_secret_shaped_keys(object: &mut serde_json::Map<String, serde_json::Value>) {
    let renames: Vec<String> = object
        .keys()
        .filter(|key| session_shaped(key) || contains_embedded_secret(key))
        .cloned()
        .collect();
    for key in renames {
        if let Some(slot) = object.remove(&key) {
            let masked = if session_shaped(&key) {
                mask(&key)
            } else {
                mask_embedded_secrets(&key)
            };
            object.insert(masked, slot);
        }
    }
}

/// Redact one unknown field of the selection-affinity document,
/// mirroring the generic walk's per-field branches. Walking the
/// value alone loses the field name, so a credential-named
/// scalar (`api_key: 123456789`, `api_key: "abc12"`) reached the
/// generic walk as a bare number/plain string and rode out
/// verbatim; the name must decide masking exactly as it does
/// inside `redact_credential_shaped`.
fn redact_unknown_field(key: &str, slot: &mut serde_json::Value) {
    let normalized = crate::normalized_field_name(key);
    if crate::credential_shaped_name(key) {
        if matches!(normalized.as_str(), "username" | "user" | "login")
            && slot.is_string()
        {
            *slot = serde_json::json!("");
        } else if crate::credential_numeric_is_secret(key) && slot.is_number() {
            *slot = serde_json::json!(mask(&slot.to_string()));
        } else {
            mask_credential_value_named(slot, key);
        }
    } else if normalized.contains("proxyurl")
        || normalized == "url"
        || normalized.ends_with("url")
    {
        if let Some(raw) = slot.as_str() {
            *slot = serde_json::json!(sanitize_url_for_redaction(raw));
        } else {
            redact_credential_shaped(slot);
        }
    } else if normalized == "providerspecificdata" {
        *slot = serde_json::Value::Null;
    } else {
        redact_credential_shaped(slot);
    }
}

/// Mask a `{name, value}` credential pair sitting directly on
/// one of the selection-affinity objects (top level, a pin,
/// stats), mirroring the generic walk's object-level pair step
/// in `redact_credential_shaped`. The unknown-field loops walk
/// each field alone, so neither `name: "api_key"` nor its
/// `value` slot is credential-shaped by itself and the secret
/// rode out verbatim; only the object as a whole shows the pair.
fn redact_credential_pair(object: &mut serde_json::Map<String, serde_json::Value>) {
    if let Some((pair_name, value_keys)) = crate::credential_pair_values(object) {
        for value_key in value_keys {
            if let Some(slot) = object.get_mut(&value_key) {
                mask_credential_value_named(slot, &pair_name);
            }
        }
    }
}

/// Dedicated redactor for the selection-affinity document. Pin
/// keys embed a conversation hash and pins name the account and
/// cache group, so those are stripped; provider/model and every
/// numeric counter stay, keeping the document shape-valid for
/// the restore validator. Unknown/future fields still get the
/// generic walk. Fail closed on any misshapen known field.
fn redact_selection_affinity(text: &str) -> Result<String, String> {
    let mut value = parse_redactable(text)?;
    let object = value.as_object_mut().ok_or_else(|| {
        "selection affinity document is not an object; cannot redact safely".to_string()
    })?;
    rename_secret_shaped_keys(object);
    redact_credential_pair(object);
    for (key, slot) in object.iter_mut() {
        if key != "pins" && key != "stats" {
            redact_unknown_field(key, slot);
        }
    }
    if let Some(pins) = object.get_mut("pins") {
        let pins = pins.as_object_mut().ok_or_else(|| {
            "selection affinity pins is not an object; cannot redact safely".to_string()
        })?;
        let mut masked = serde_json::Map::new();
        for (pin_key, pin) in pins.iter_mut() {
            let pin = pin.as_object_mut().ok_or_else(|| {
                "selection affinity pin is not an object; cannot redact safely".to_string()
            })?;
            for field in ["account_key", "group"] {
                match pin.get(field) {
                    None => {}
                    Some(serde_json::Value::String(_)) => {
                        pin.insert(field.to_string(), serde_json::json!(""));
                    }
                    Some(_) => {
                        return Err(format!(
                            "selection affinity pin {field} is not a string; cannot redact safely"
                        ))
                    }
                }
            }
            // Provider/model stay (normal ids unchanged), but
            // they are exempt from the generic walk, so shape-
            // check them here: a misshapen object/array under
            // either name would otherwise ride out verbatim,
            // secrets included. Embedded secret shapes inside
            // an otherwise string id mask in place.
            for field in ["provider", "model"] {
                let masked = match pin.get(field) {
                    None => None,
                    Some(serde_json::Value::String(raw)) => {
                        Some(mask_embedded_secrets(raw))
                    }
                    Some(_) => {
                        return Err(format!(
                            "selection affinity pin {field} is not a string; cannot redact safely"
                        ))
                    }
                };
                if let Some(masked) = masked {
                    pin.insert(field.to_string(), serde_json::json!(masked));
                }
            }
            for field in ["est_prefix_tokens", "created_ms", "last_seen_ms", "hits"] {
                if pin.get(field).is_some_and(|v| v.as_u64().is_none()) {
                    return Err(format!(
                        "selection affinity pin {field} is not a count; cannot redact safely"
                    ));
                }
            }
            rename_secret_shaped_keys(pin);
            redact_credential_pair(pin);
            for (key, slot) in pin.iter_mut() {
                if !matches!(
                    key.as_str(),
                    "provider"
                        | "model"
                        | "account_key"
                        | "group"
                        | "est_prefix_tokens"
                        | "created_ms"
                        | "last_seen_ms"
                        | "hits"
                ) {
                    redact_unknown_field(key, slot);
                }
            }
            masked.insert(mask(pin_key), serde_json::Value::Object(pin.clone()));
        }
        *pins = masked;
    }
    if let Some(stats) = object.get_mut("stats") {
        let stats = stats.as_object_mut().ok_or_else(|| {
            "selection affinity stats is not an object; cannot redact safely".to_string()
        })?;
        for field in SELECTION_AFFINITY_STATS_COUNTERS {
            if stats.get(*field).is_some_and(|v| v.as_u64().is_none()) {
                return Err(format!(
                    "selection affinity stats {field} is not a count; cannot redact safely"
                ));
            }
        }
        if let Some(counts) = stats.get_mut("reason_counts") {
            let counts = counts.as_object_mut().ok_or_else(|| {
                "selection affinity reason_counts is not an object; cannot redact safely"
                    .to_string()
            })?;
            if counts.values().any(|v| v.as_u64().is_none()) {
                return Err(
                    "selection affinity reason_counts holds a non-count; cannot redact safely"
                        .to_string(),
                );
            }
            // Reason names are normally plain labels and stay
            // verbatim; a secret/session-shaped key is not a
            // reason and renames like the generic walk renames.
            rename_secret_shaped_keys(counts);
        }
        rename_secret_shaped_keys(stats);
        redact_credential_pair(stats);
        for (key, slot) in stats.iter_mut() {
            if key != "reason_counts"
                && !SELECTION_AFFINITY_STATS_COUNTERS.contains(&key.as_str())
            {
                redact_unknown_field(key, slot);
            }
        }
    }
    finish_redaction(&value)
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
            let masked = sanitize_url_for_redaction(raw);
            object.insert(field.to_string(), serde_json::json!(masked));
            Ok(())
        }
        Some(_) => Err(format!("field {field} is not a string; cannot redact safely")),
    }
}

/// Mask a credential-shaped value without changing its JSON type.
///
/// Strings mask, arrays mask element-wise, objects recurse (their own
/// credential-shaped fields mask in turn). Booleans and numbers are
/// left alone: a flag like `security.show_full_api_keys` merely
/// *contains* "apikey" in its name, and nulling it produced a redacted
/// settings document the restore validator rejected — the backup was
/// unrestorable even with `allow_redacted`. A bool/number cannot carry
/// a credential string, so keeping it leaks nothing and keeps the
/// document shape-valid.
/// As above, with the field name for the numeric rule: a numeric
/// credential (`{"api_key": 123456789}`, `{"backup_codes": [123456]}`)
/// is the secret itself, generic names included; numeric
/// neighbours (`session_window`, `status_code`) and booleans keep
/// their type and value.
fn mask_credential_value_named(slot: &mut serde_json::Value, name: &str) {
    match slot {
        serde_json::Value::String(raw) => *slot = serde_json::json!(mask(raw)),
        serde_json::Value::Array(rows) => {
            for row in rows {
                mask_credential_value_named(row, name);
            }
        }
        // An object under a credential-shaped key (`auth: {...}`,
        // `credentials: {...}`): every string leaf is suspect, whatever
        // its own field name, so mask them all — types (and therefore
        // restore validity) are preserved, unlike the old null-the-
        // whole-value pass.
        serde_json::Value::Object(object) => {
            for (key, leaf) in object.iter_mut() {
                mask_credential_value_named(leaf, key);
            }
        }
        // Numeric leaf under a credential context masks
        // whatever its leaf name (`password: {value: 123456}`),
        // except numeric neighbours (`window`, `count`, ...).
        serde_json::Value::Number(number)
            if !crate::credential_numeric_is_neighbour(name)
                && number.to_string().len() >= 4 =>
        {
            *slot = serde_json::json!(mask(&number.to_string()));
        }
        _ => {}
    }
}

/// Dashboard / OpenCode lane session-id shape check.
fn session_shaped(text: &str) -> bool {
    // Dashboard session token (sess_ + hex) or OpenCode lane
    // session id (ses_ + official shape / warm-list entries).
    (text.starts_with("sess_") && text.len() >= 20)
        || (text.starts_with("ses_") && text.len() >= 12)
}

thread_local! {
    /// Live session ids (warm + memo + warm_refusals, any shape)
    /// snapshotted for one redacted export, so a non-`ses_` warm id
    /// embedded in another document's string is masked too. Set by
    /// the export entry points; empty outside them.
    static KNOWN_SESSION_IDS: std::cell::RefCell<ExactValueMasker> =
        const { std::cell::RefCell::new(ExactValueMasker::empty()) };
}

/// Install the known-session-id snapshot for a redacted export;
/// clears it on drop, including early returns.
struct KnownSessionIdsGuard;

impl KnownSessionIdsGuard {
    /// Live ids plus ids extracted from the documents actually
    /// being redacted (a stored snapshot's memo, the on-disk memo
    /// behind a filtered export). Live-only seeding leaked a
    /// snapshot's non-`ses_` warm id embedded in another document
    /// of the same snapshot: this process never held that id.
    fn install_with(document_ids: Vec<String>) -> Self {
        // Only non-`ses_`/`sess_` ids need exact matching; the
        // prefix scan in mask_embedded_secrets covers the rest,
        // and scanning a thousand memo ids per string is waste.
        let mut ids: Vec<String> = crate::opencode_free::all_session_ids()
            .into_iter()
            .chain(document_ids)
            .filter(|id|
                id.len() >= 5 && !id.starts_with("ses_") && !id.starts_with("sess_"))
            .collect();
        ids.sort_by_key(|id| std::cmp::Reverse(id.len()));
        ids.dedup();
        KNOWN_SESSION_IDS
            .with(|slot| *slot.borrow_mut() = ExactValueMasker::new(ids));
        Self
    }
}

/// Every session id a sessions document carries, in every shape
/// the redactor knows: memo seed hashes and `session` values,
/// warm lane ids, warm-refusal keys, and any string under a
/// session-shaped key in unknown/future fields.
///
/// Known fields are shape-checked exactly as the owner persists
/// them (`SessionFile` in opencode_free) and any misshape is an
/// error, never a smaller seed set: a filtered redacted export
/// that does not select the memo still seeds from it, and seeding
/// fail-open let an embedded warm id ride out in another document
/// whenever the memo was misshapen in a way the old `and_then`
/// walk silently skipped.
fn extract_session_ids(text: &str) -> Result<Vec<String>, String> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| {
        format!("{SESSION_DOCUMENT} is not valid JSON ({e})")
    })?;
    let object = value.as_object().ok_or_else(|| {
        format!("{SESSION_DOCUMENT} is not an object")
    })?;
    let misshapen = |what: &str| {
        format!("{SESSION_DOCUMENT} {what} is misshapen; cannot seed session ids safely")
    };
    let mut ids = Vec::new();
    if let Some(memo) = object.get("memo") {
        let memo = memo.as_object().ok_or_else(|| misshapen("memo"))?;
        for (seed_hash, entry) in memo {
            ids.push(seed_hash.clone());
            let entry = entry.as_object().ok_or_else(|| misshapen("memo entry"))?;
            match entry.get("session") {
                Some(serde_json::Value::String(session)) => ids.push(session.clone()),
                _ => return Err(misshapen("memo entry session")),
            }
        }
    }
    if let Some(warm) = object.get("warm") {
        let warm = warm.as_object().ok_or_else(|| misshapen("warm"))?;
        for lane in warm.values() {
            let rows = lane.as_array().ok_or_else(|| misshapen("warm lane"))?;
            for row in rows {
                match row {
                    serde_json::Value::String(id) => ids.push(id.clone()),
                    _ => return Err(misshapen("warm lane id")),
                }
            }
        }
    }
    if let Some(refusals) = object.get("warm_refusals") {
        let refusals = refusals
            .as_object()
            .ok_or_else(|| misshapen("warm_refusals"))?;
        for lane in refusals.values() {
            let lane = lane
                .as_object()
                .ok_or_else(|| misshapen("warm_refusals lane"))?;
            for (id, count) in lane {
                if count.as_u64().is_none() {
                    return Err(misshapen("warm_refusals count"));
                }
                ids.push(id.clone());
            }
        }
    }
    fn collect_leaves(value: &serde_json::Value, ids: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(object) => {
                for (key, slot) in object {
                    ids.push(key.clone());
                    collect_leaves(slot, ids);
                }
            }
            serde_json::Value::Array(rows) => {
                for row in rows {
                    collect_leaves(row, ids);
                }
            }
            serde_json::Value::String(raw) => ids.push(raw.clone()),
            serde_json::Value::Number(raw) => ids.push(raw.to_string()),
            _ => {}
        }
    }
    fn walk(value: &serde_json::Value, ids: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(object) => {
                for (key, slot) in object {
                    if crate::credential_shaped_name(key) {
                        collect_leaves(slot, ids);
                    }
                    walk(slot, ids);
                }
            }
            serde_json::Value::Array(rows) => {
                for row in rows {
                    walk(row, ids);
                }
            }
            _ => {}
        }
    }
    walk(&value, &mut ids);
    Ok(ids)
}

impl Drop for KnownSessionIdsGuard {
    fn drop(&mut self) {
        KNOWN_SESSION_IDS
            .with(|slot| *slot.borrow_mut() = ExactValueMasker::empty());
    }
}

thread_local! {
    /// Credential values the secret documents carry, snapshotted
    /// for one redacted export/copy so a known key copied bare
    /// into a non-credential field of another document masks
    /// exact. Set by the export/copy entry points; empty outside
    /// them.
    static KNOWN_CREDENTIAL_VALUES: std::cell::RefCell<ExactValueMasker> =
        const { std::cell::RefCell::new(ExactValueMasker::empty()) };
}

/// Install the known-credential-value snapshot for a redacted
/// export/copy; clears it on drop, including early returns.
struct KnownCredentialValuesGuard;

impl KnownCredentialValuesGuard {
    fn install(values: Vec<String>) -> Self {
        // Exact replacement is blunt: a short or vocabulary value
        // (`bearer`, `password`, a 4-digit PIN) would mask prose,
        // field names and unrelated ids wherever the substring
        // occurs. Six-plus characters, not a placeholder, not
        // shape-metadata vocabulary, not a repeated-char or
        // already-masked form. Shorter credentials still mask in
        // their own credential fields and assignment/scheme
        // shapes; only the bare-copy backstop needs the floor.
        let mut values: Vec<String> = values
            .into_iter()
            .map(|value| value.trim().to_string())
            .filter(|value| {
                value.chars().count() >= 6
                    && !crate::value_looks_like_placeholder(value)
                    && !crate::credential_metadata_is_enum("type", value)
                    && !value.chars().all(|c| value.starts_with(c))
                    && !(value == "****"
                        || value.strip_suffix("****").is_some_and(|prefix| {
                            prefix.chars().count() <= 2
                        }))
            })
            .collect();
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        values.dedup();
        KNOWN_CREDENTIAL_VALUES
            .with(|slot| *slot.borrow_mut() = ExactValueMasker::new(values));
        Self
    }
}

impl Drop for KnownCredentialValuesGuard {
    fn drop(&mut self) {
        KNOWN_CREDENTIAL_VALUES
            .with(|slot| *slot.borrow_mut() = ExactValueMasker::empty());
    }
}

/// Every credential value one stored document carries, via the
/// same collector request seeding uses
/// (`secret_redaction::known_credential_values`), so the backup
/// backstop and the request surface cannot diverge.
fn collect_known_credential_values(
    name: &str,
    text: &str,
) -> Result<Vec<String>, String> {
    let mut value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("{name} is not valid JSON ({e})"))?;
    if name == "selection-affinity.json" {
        // `pins` is credential-shaped (the PIN family), so the
        // collector treats every pin leaf as credential-context
        // and seeds the pin's public provider/model ids and
        // numeric counters as known credential values; the
        // exact-match backstop then masks the id itself in the
        // redacted export (`provider: "openai"` -> `"****"`),
        // contradicting the dedicated redactor, which keeps
        // those known fields verbatim. Drop exactly the fields
        // `redact_selection_affinity` exempts as non-secret
        // before collecting; `account_key`, `group` and every
        // unknown/pair field in a pin still seed.
        if let Some(pins) = value
            .as_object_mut()
            .and_then(|object| object.get_mut("pins"))
            .and_then(|pins| pins.as_object_mut())
        {
            for pin in pins.values_mut() {
                if let Some(pin) = pin.as_object_mut() {
                    for field in [
                        "provider",
                        "model",
                        "est_prefix_tokens",
                        "created_ms",
                        "last_seen_ms",
                        "hits",
                    ] {
                        pin.remove(field);
                    }
                }
            }
        }
    }
    Ok(crate::server::secret_redaction::known_credential_values(
        &value,
    ))
}

/// Exact-value masker over one snapshot of known secret values
/// (credential values or session ids), built once per redacted
/// export/copy.
///
/// The previous per-value `contains`/`replace` loop scanned the
/// whole text once per known value — values x bytes, under the
/// backup io lock, for every string leaf. 10k values against a
/// 10MB document is 100GB of scanning. An Aho-Corasick automaton
/// finds every occurrence in one pass over the bytes, however
/// many values are seeded.
///
/// Semantics match the old loop, longest value first: among
/// overlapping occurrences the longest masks, so the tail of a
/// longer secret never rides out because a shorter value started
/// earlier. Masking can also form a star-bearing value across a
/// mask boundary (`zz****` + following text); those re-scan
/// until stable. A match flood (crafted overlapping values)
/// fails closed to a whole-string mask instead of collecting
/// unbounded matches, and an automaton that cannot build does
/// the same — never a weaker redaction.
struct ExactValueMasker {
    values: Vec<String>,
    automaton: Option<aho_corasick::AhoCorasick>,
    /// Any value contains `*`: only then can masking form a new
    /// occurrence across a mask boundary (every mask contains
    /// `****`), so only then is a re-scan needed.
    star_bearing: bool,
    broken: bool,
}

impl ExactValueMasker {
    const fn empty() -> Self {
        Self {
            values: Vec::new(),
            automaton: None,
            star_bearing: false,
            broken: false,
        }
    }

    fn new(values: Vec<String>) -> Self {
        let star_bearing = values.iter().any(|value| value.contains('*'));
        let (automaton, broken) = if values.is_empty() {
            (None, false)
        } else {
            match aho_corasick::AhoCorasick::new(&values) {
                Ok(automaton) => (Some(automaton), false),
                Err(_) => (None, true),
            }
        };
        Self {
            values,
            automaton,
            star_bearing,
            broken,
        }
    }

    fn mask(&self, text: &str) -> String {
        if text.is_empty() || self.values.is_empty() {
            return text.to_string();
        }
        if self.broken {
            return "****".to_string();
        }
        let Some(automaton) = &self.automaton else {
            return "****".to_string();
        };
        let mut current = text.to_string();
        // Bounded re-scan for boundary-formed values; still
        // matching after the bound fails closed whole-string.
        for _ in 0..8 {
            // Match budget: legitimate occurrences are at least
            // five bytes and mostly non-overlapping, so a quarter
            // of the byte length plus slack is generous. Past it
            // the values are crafted to flood; mask whole.
            let budget = current.len() / 4 + 4096;
            let mut matches: Vec<(usize, usize, usize)> = Vec::new();
            for found in automaton.find_overlapping_iter(&current) {
                if matches.len() >= budget {
                    return "****".to_string();
                }
                matches.push((
                    found.start(),
                    found.end(),
                    found.pattern().as_usize(),
                ));
            }
            if matches.is_empty() {
                return current;
            }
            // Longest first, then earliest: the old loop's order.
            matches.sort_by(|a, b| {
                (b.1 - b.0).cmp(&(a.1 - a.0)).then(a.0.cmp(&b.0))
            });
            let mut accepted: std::collections::BTreeMap<usize, (usize, usize)> =
                std::collections::BTreeMap::new();
            for (start, end, pattern) in matches {
                let overlaps_before = accepted
                    .range(..=start)
                    .next_back()
                    .is_some_and(|(_, &(before_end, _))| before_end > start);
                let overlaps_after = accepted
                    .range(start..)
                    .next()
                    .is_some_and(|(&after_start, _)| after_start < end);
                if !overlaps_before && !overlaps_after {
                    accepted.insert(start, (end, pattern));
                }
            }
            let mut masked = String::with_capacity(current.len());
            let mut cursor = 0;
            for (start, (end, pattern)) in accepted {
                masked.push_str(&current[cursor..start]);
                masked.push_str(&mask(&self.values[pattern]));
                cursor = end;
            }
            masked.push_str(&current[cursor..]);
            current = masked;
            if !self.star_bearing {
                return current;
            }
        }
        if automaton.find(&current).is_some() {
            return "****".to_string();
        }
        current
    }
}

/// Mask exact occurrences of the snapshotted known credential
/// values. No-op outside a redacted export/copy.
fn mask_known_credential_values(text: &str) -> String {
    KNOWN_CREDENTIAL_VALUES.with(|slot| slot.borrow().mask(text))
}

/// Mask secrets embedded inside a larger string — a note
/// (`"lane ses_… was warm"`, `"key sk-… rejected"`,
/// `"Authorization: Bearer …"`, `"api_key=…"`), a map key, a URL
/// path segment. Whole-string prefix checks missed these and a
/// redacted export carried the live secret verbatim. The
/// surrounding text survives; only the token is masked. A prefix
/// glued to a word (`houses_…`) is not a session id and is left
/// alone.
fn mask_embedded_secrets(text: &str) -> String {
    // Known credential values exact first, before any shape pass
    // can partially mask one and break the exact match: a plain
    // key with no known prefix, scheme or assignment context is
    // still a known secret wherever it was copied.
    let known_masked = mask_known_credential_values(text);
    let text = known_masked.as_str();
    // Redaction's shape pass next: it knows shapes this scan does
    // not (`cfat_…`, lowercase `akia…`/`aiza…`, dotted token tails),
    // and its masks (`sk****`) are inert to the scan below, which
    // adds session ids, Basic, assignments and known ids.
    let shaped = crate::server::secret_redaction::mask_embedded_credential_shapes(text);
    // YAML alias definitions (`x: &a <secret>` referenced by
    // `api_key: *a`) may sit before the assignment that proves
    // them secret; mask those spans before the left-to-right
    // scan emits them.
    let shaped = {
        let mut spans: Vec<(usize, usize)> = crate::credential_assignments(&shaped)
            .into_iter()
            .filter(|found| found.alias_definition)
            .map(|found| (found.value_start, found.value_end))
            .collect();
        if spans.is_empty() {
            shaped
        } else {
            spans.sort_unstable();
            let mut masked = String::with_capacity(shaped.len());
            let mut cursor = 0;
            for (start, end) in spans {
                if start < cursor {
                    continue;
                }
                masked.push_str(&shaped[cursor..start]);
                masked.push_str(&mask(&shaped[start..end]));
                cursor = end;
            }
            masked.push_str(&shaped[cursor..]);
            masked
        }
    };
    let text = shaped.as_str();
    // Exact known session ids next: their shape is not guaranteed.
    let owned = KNOWN_SESSION_IDS.with(|slot| slot.borrow().mask(text));
    let text: &str = &owned;
    // Prefixed shapes, Bearer/Basic and the JWT/PEM/sk_live/npm
    // catalogue already ran in `mask_embedded_credential_shapes`
    // above — one catalogue, no divergent copy here. What remains
    // is the shared embedded-assignment grammar.
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let boundary =
            i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if boundary {
            if let Some(found) = crate::credential_assignment_at(text, i) {
                let value = &text[found.value_start..found.value_end];
                let numeric_neighbour = !value.trim().is_empty()
                    && value.trim().chars().all(|c| c.is_ascii_digit())
                    && !crate::credential_embedded_numeric_is_secret(&found.name);
                if !numeric_neighbour
                    && found.value_start >= i
                    && found.value_end - found.value_start >= 4
                {
                    out.push_str(&text[i..found.value_start]);
                    out.push_str(&mask(&text[found.value_start..found.value_end]));
                    i = found.value_end;
                    continue;
                }
            }
        }
        let ch_len = rest.chars().next().map(char::len_utf8).unwrap_or(1);
        out.push_str(&text[i..i + ch_len]);
        i += ch_len;
    }
    out
}

fn contains_embedded_secret(text: &str) -> bool {
    mask_embedded_secrets(text) != text
}

/// Defence in depth for unknown/future fields in a secret document: mask any
/// value whose key is credential-shaped, wherever it nests. Masking a
/// same-named non-secret in a *redacted* export is acceptable; leaking one
/// is not.
fn redact_credential_shaped(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            // Session ids as object KEYS (warm_refusals:
            // {lane: {"ses_…": count}}) leak exactly like values.
            let renames: Vec<String> = object
                .keys()
                .filter(|key| session_shaped(key) || contains_embedded_secret(key))
                .cloned()
                .collect();
            for key in renames {
                if let Some(slot) = object.remove(&key) {
                    let masked = if session_shaped(&key) {
                        mask(&key)
                    } else {
                        mask_embedded_secrets(&key)
                    };
                    object.insert(masked, slot);
                }
            }
            // One credential-family list, shared with redaction
            // seeding (`credential_shaped_name`).
            // Duplicate pair value slots are all credential
            // slots (BLOCK8): mask every one, not just first.
            if let Some((pair_name, value_keys)) =
                crate::credential_pair_values(object)
            {
                for value_key in value_keys {
                    if let Some(slot) = object.get_mut(&value_key) {
                        mask_credential_value_named(slot, &pair_name);
                    }
                }
            }
            for (key, slot) in object.iter_mut() {
                let normalized = crate::normalized_field_name(key);
                // The shared family covers the opencode-free-sessions
                // shapes (`memo: {hash: {session: "ses_…"}}`, warm
                // lists); numeric neighbours
                // (sticky_session_window_seconds) survive because
                // mask_credential_value leaves numbers/bools alone —
                // except a numeric password-family value (PIN/OTP),
                // which is the secret.
                let credential_shaped = crate::credential_shaped_name(key);
                if credential_shaped {
                    if matches!(normalized.as_str(), "username" | "user" | "login")
                        && slot.is_string()
                    {
                        *slot = serde_json::json!("");
                    } else if crate::credential_numeric_is_secret(key)
                        && slot.is_number()
                    {
                        *slot = serde_json::json!(mask(&slot.to_string()));
                    } else {
                        mask_credential_value_named(slot, key);
                    }
                } else if normalized.contains("proxyurl") || normalized == "url" || normalized.ends_with("url") {
                    if let Some(raw) = slot.as_str() {
                        // sanitize_url_for_redaction already runs
                        // mask_embedded_secrets (incl. the shape pass).
                        *slot = serde_json::json!(sanitize_url_for_redaction(raw));
                    } else {
                        redact_credential_shaped(slot);
                    }
                } else if normalized == "providerspecificdata" {
                    *slot = serde_json::Value::Null;
                } else {
                    redact_credential_shaped(slot);
                }
            }
        }
        serde_json::Value::Array(rows) => {
            for row in rows {
                redact_credential_shaped(row);
            }
        }
        serde_json::Value::String(raw) => {
            if raw.contains("://") {
                *raw = sanitize_url_for_redaction(raw);
            } else {
                *raw = mask_embedded_secrets(raw);
            }
        }
        _ => {}
    }
}

/// Strip URL userinfo and mask secret-shaped query values: a base_url /
/// webhook / proxy URL must not leak credentials in a redacted export.
fn sanitize_url_for_redaction(raw: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(raw.trim()) else {
        return mask_embedded_secrets(
            &crate::server::settings_store::mask_proxy_url(Some(raw)).unwrap_or_default(),
        );
    };
    let had_userinfo = !url.username().is_empty() || url.password().is_some();
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    // Token-like path segments are credentials (webhook URLs);
    // ordinary routing words stay so the export stays debuggable.
    let path = url
        .path()
        .split('/')
        .map(|segment| {
            if crate::token_like_url_segment(&crate::percent_decode(segment, false)) {
                "****"
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    if had_userinfo {
        if let Some(host) = url.host_str().map(str::to_string) {
            let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
            return mask_embedded_secrets(&format!(
                "{}://****@{host}{port}{path}",
                url.scheme()
            ));
        }
    }
    url.set_path(&path);
    mask_embedded_secrets(url.as_str())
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
        if let Some(oauth) = object.get_mut("oauth").filter(|oauth| !oauth.is_null()) {
            let oauth = oauth.as_object_mut().ok_or_else(|| {
                "provider connection oauth is not an object; cannot redact safely".to_string()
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
    let object = value.as_object_mut().ok_or_else(||
        "proxies document is not an object; cannot redact safely".to_string())?;
    if let Some(proxies) = object.get_mut("proxies") {
        let rows = proxies.as_array_mut().ok_or_else(||
            "proxies list is not an array; cannot redact safely".to_string())?;
        for row in rows {
            let row = row.as_object_mut().ok_or_else(||
                "proxy row is not an object; cannot redact safely".to_string())?;
            mask_proxy_field(row, "url")?;
            if row.contains_key("username") {
                row.insert("username".to_string(), serde_json::json!(""));
            }
            for field in ["password", "relay_token", "relayToken"] {
                mask_string_field(row, field)?;
            }
        }
    }
    redact_credential_shaped(&mut value);
    finish_redaction(&value)
}

fn redact_api_keys(text: &str) -> Result<String, String> {
    let mut value = parse_redactable(text)?;
    let rows = value.as_array_mut().ok_or_else(||
        "api keys document is not an array; cannot redact safely".to_string())?;
    for row in rows {
        let object = row.as_object_mut().ok_or_else(||
            "api key row is not an object; cannot redact safely".to_string())?;
        mask_string_field(object, "key")?;
    }
    redact_credential_shaped(&mut value);
    finish_redaction(&value)
}

fn redact_dashboard_auth(text: &str) -> Result<String, String> {
    let mut value = parse_redactable(text)?;
    let object = value.as_object().ok_or_else(|| {
        "dashboard auth document is not an object; cannot redact safely".to_string()
    })?;
    // Fail closed on misshapen known fields, as the old masking did:
    // a non-string hash/salt/kdf means the live record is corrupt and
    // a redacted export must not silently paper over it.
    for field in ["password_sha256", "salt", "kdf"] {
        match object.get(field) {
            None | Some(serde_json::Value::Null) | Some(serde_json::Value::String(_)) => {}
            Some(_) => {
                return Err(format!(
                    "field {field} is not a string; cannot redact safely"
                ))
            }
        }
    }
    // Mask unknown/future credential-shaped fields first; the known
    // fields are overwritten with shape-valid placeholders below, so
    // this pass must not run afterwards and re-mask them.
    redact_credential_shaped(&mut value);
    let object = value.as_object_mut().expect("checked object above");
    // The placeholders must satisfy the strict auth validator: a
    // "ab****" mask is not a sha256 hex digest and a masked kdf name
    // is an unknown kdf. An all-zero hash is a valid digest shape
    // with no known password. (A redacted restore preserves live
    // credentials and never installs this placeholder; the shape
    // keeps the export itself valid and recognisable as redacted.)
    object.insert(
        "password_sha256".to_string(),
        serde_json::json!("0".repeat(64)),
    );
    // Keep the masked salt ("ca****"): it is shape-valid as-is and its
    // mask marker is what flags a mode-flipped redacted backup as
    // carrying masked secrets. Guarantee one exists.
    let salt_masked = object
        .get("salt")
        .and_then(|s| s.as_str())
        .is_some_and(|s| s.contains("****"));
    if !salt_masked {
        object.insert("salt".to_string(), serde_json::json!("****"));
    }
    // KDF metadata: drop it rather than mask (a masked kdf name is an
    // unknown kdf, and a masked iteration count / default flag would
    // not parse on restore). The placeholder reads as a legacy record.
    object.insert("redacted_placeholder".to_string(), serde_json::json!(true));
    object.remove("kdf");
    object.remove("kdf_iterations");
    object.remove("default_password");
    finish_redaction(&value)
}

/// Mask one credential the same way the API masks it, with a
/// short-secret floor: revealing two characters of a five-to-eight
/// character secret (a PIN, an OTP, a short password) gives away a
/// large fraction of it, so short secrets mask whole.
fn mask(raw: &str) -> String {
    // Idempotent: the per-document mask runs before the generic
    // credential-shaped walk, which masks the same field again.
    // Without this, "sk****" (6 chars) fell under the short-secret
    // floor on the second pass and degraded to a bare "****",
    // losing which key shape the field held. A value already in
    // mask form (at most two revealed chars + "****") reveals
    // nothing the mask itself would not.
    let trimmed = raw.trim();
    if trimmed == "****"
        || trimmed
            .strip_suffix("****")
            .is_some_and(|prefix| prefix.chars().count() <= 2)
    {
        return trimmed.to_string();
    }
    if raw.trim().chars().count() <= 8 {
        return if raw.trim().is_empty() {
            String::new()
        } else {
            "****".to_string()
        };
    }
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
    /// Absent documents deleted because the backup was a complete export.
    pub deleted_absent: Vec<String>,
    /// Placeholder neutralizations and other restore-time warnings.
    pub warnings: Vec<String>,
    /// Documents whose bytes did not change, so no write was needed.
    pub unchanged: Vec<String>,
    /// A `history.db` snapshot was staged and will replace the live
    /// database on the next boot (restart required, as for documents).
    pub history_db_pending_restart: bool,
    /// Provenance of what was restored, in the response itself:
    /// declared `mode` can lie in an uploaded file, so the
    /// effective verdict rides beside it, with completeness, the
    /// omissions, and every planned deletion (`would_delete`,
    /// including a staged history deletion / cleared pending
    /// restore) next to the deletions that actually landed
    /// (`deleted_absent`). A restore response that named only
    /// writes hid the destructive half (Eli BLOCK4 B5).
    pub declared_mode: String,
    pub effectively_redacted: bool,
    pub complete: bool,
    pub history_included: bool,
    pub omissions: Vec<String>,
    pub would_delete: Vec<String>,
}

/// Validate a backup exactly as a restore would, without writing anything.
///
/// This is the shared check behind inspect and dry-run: a broken document, a
/// future format version, an unknown mode, an inconsistent entry
/// (`present: false` carrying content, `present: true` with none), and a
/// redacted backup without `allow_redacted` all fail here, so a preview can
/// never promise a restore that the real thing would refuse. Returns the
/// names of the documents that would be restored.
pub fn validate_backup(backup: &Backup, allow_redacted: bool) -> Result<Vec<String>, String> {
    Ok(preview_backup(backup, allow_redacted, false)?.would_write)
}

/// What a restore would do, for inspect/dry-run: writes AND deletions
/// AND the warnings (migrations, preserved credentials) the real
/// restore will report. A preview that lists only writes hides the
/// destructive half of a complete restore (Eli B8).
#[derive(Debug, Clone, Serialize)]
pub struct BackupPreview {
    pub would_write: Vec<String>,
    pub would_delete: Vec<String>,
    pub skipped_absent: Vec<String>,
    /// Tracked documents with no entry in this backup at all
    /// (missing, not absent): restore leaves them untouched.
    pub missing_documents: Vec<String>,
    /// History fate (see [`HistoryAction`]): preview truth
    /// includes what happens to a previously staged restore,
    /// which the backup alone cannot say — the caller supplies
    /// whether one is pending on this host.
    pub history_action: String,
    pub pending_history_present: bool,
    pub warnings: Vec<String>,
}

pub fn preview_backup(
    backup: &Backup,
    allow_redacted: bool,
    pending_history_present: bool,
) -> Result<BackupPreview, String> {
    preview_backup_with_host(
        backup,
        allow_redacted,
        pending_history_present,
        HostAuthState::default(),
    )
}

/// [`preview_backup`] with this host's auth state, so the
/// dashboard-auth warning names the fallback that will actually
/// happen here (env pin / quarantine lock / CHANGEME).
pub fn preview_backup_with_host(
    backup: &Backup,
    allow_redacted: bool,
    pending_history_present: bool,
    host: HostAuthState,
) -> Result<BackupPreview, String> {
    let (plan, skipped_absent, mut deleted_absent, history_db, mut warnings) =
        validated_documents(backup, allow_redacted, host)?;
    let mut would_write: Vec<String> =
        plan.into_iter().map(|(name, _)| name.to_string()).collect();
    let action = backup.history_action();
    debug_assert_eq!(history_db.is_some(), action == HistoryAction::StageSnapshot);
    match action {
        HistoryAction::StageSnapshot => {
            would_write.push(HISTORY_DB_DOCUMENT.to_string());
            warnings.push(if pending_history_present {
                "history.db snapshot will be staged, replacing the previously staged history restore, and will replace the live database on the next restart"
                    .to_string()
            } else {
                "history.db snapshot will be staged and will replace the live database on the next restart"
                    .to_string()
            });
        }
        HistoryAction::StageDeletion => {
            deleted_absent.push(HISTORY_DB_DOCUMENT.to_string());
            if pending_history_present {
                deleted_absent
                    .push(crate::history::PENDING_RESTORE_FILE.to_string());
            }
            warnings.push(
                "history.db absent in this complete full backup: live request history and audit will be deleted on the next restart"
                    .to_string(),
            );
        }
        HistoryAction::ClearPending => {
            if pending_history_present {
                deleted_absent
                    .push(crate::history::PENDING_RESTORE_FILE.to_string());
                warnings.push(
                    "a previously staged history.db restore will be cleared: a complete redacted restore preserves live history"
                        .to_string(),
                );
            } else {
                warnings.push(
                    "complete redacted restore preserves live history; no staged history restore is pending to clear"
                        .to_string(),
                );
            }
        }
        HistoryAction::RetainPending => {
            if pending_history_present {
                warnings.push(
                    "a previously staged history.db restore is still pending and will replace the live database on the next restart (this filtered restore does not select history.db)"
                        .to_string(),
                );
            } else {
                warnings.push(
                    "filtered restore does not select history.db; live history is untouched and no staged history restore is pending"
                        .to_string(),
                );
            }
        }
    }
    let missing_documents: Vec<String> = TRACKED
        .iter()
        .filter(|tracked|
            backup.document_state(tracked.name) == DocumentState::Missing)
        .map(|tracked| tracked.name.to_string())
        .collect();
    Ok(BackupPreview {
        would_write,
        would_delete: deleted_absent,
        skipped_absent,
        missing_documents,
        history_action: action.as_str().to_string(),
        pending_history_present,
        warnings,
    })
}

/// Migrate-then-validate for a restored settings document: apply the
/// same lossy migrations `SettingsStore::load` applies (locale,
/// legacy strategy names) before validation, or a backup of a live
/// document the gateway itself loads fine fails its own restore
/// (Eli B6). Unknown fields survive: only the two migrated paths in
/// the JSON value are touched, and only when they change.
fn migrate_settings_document(text: &str) -> (String, Vec<String>) {
    let Ok(mut doc) = serde_json::from_str::<serde_json::Value>(text) else {
        return (text.to_string(), Vec::new());
    };
    let mut warnings = Vec::new();
    if let Some(locale) = doc
        .pointer("/ui/locale")
        .and_then(|v| v.as_str())
        .map(str::to_string)
    {
        // Every stored locale migrates, matching SettingsStore::load
        // (zh/en-* silently, anything else with the same en fallback):
        // a narrower list refused backups of documents the gateway
        // itself loads fine.
        if locale != "en" {
            if let Some(ui) = doc.get_mut("ui").and_then(|v| v.as_object_mut()) {
                ui.insert("locale".to_string(), serde_json::json!("en"));
                warnings.push(format!(
                    "settings.json: ui.locale \"{locale}\" migrated to \"en\" (English-only dashboard)"
                ));
            }
        }
    }
    if let Some(strategy) = doc
        .pointer("/proxy_defaults/default_strategy")
        .and_then(|v| v.as_str())
        .map(str::to_string)
    {
        // Legacy names migrate to their canonical spelling;
        // unknown names fall back to `priority`, exactly as
        // SettingsStore::load treats a stored document. Restore
        // used to refuse the unknown name the gateway itself loads
        // fine, making its own backup unrestorable.
        let migrated = crate::router::combo::legacy_strategy_migration(&strategy)
            .or_else(|| {
                (!crate::router::combo::is_known_strategy(&strategy))
                    .then_some("priority")
            });
        if let Some(canonical) = migrated {
            if let Some(proxy) = doc
                .get_mut("proxy_defaults")
                .and_then(|v| v.as_object_mut())
            {
                proxy.insert(
                    "default_strategy".to_string(),
                    serde_json::json!(canonical)
                );
                warnings.push(format!(
                    "settings.json: default_strategy \"{strategy}\" migrated to \"{canonical}\""
                ));
            }
        }
    }
    if let Some(presets) = doc
        .pointer_mut("/ui/compression_presets")
        .and_then(|v| v.as_array_mut())
    {
        // Custom presets named like a built-in predate the
        // validation block; rename exactly as SettingsStore::load
        // does, settings preserved, instead of refusing a backup
        // of a document the gateway itself loads fine.
        let mut names: Vec<&mut String> = presets
            .iter_mut()
            .filter_map(|preset| match preset.get_mut("name") {
                Some(serde_json::Value::String(name)) => Some(name),
                _ => None,
            })
            .collect();
        for (old, new) in
            crate::server::settings::rename_stored_builtin_presets(&mut names)
        {
            warnings.push(format!(
                "settings.json: custom compression preset \"{old}\" renamed to \"{new}\" (built-in preset name)"
            ));
        }
    }
    if warnings.is_empty() {
        (text.to_string(), warnings)
    } else {
        match serde_json::to_string_pretty(&doc) {
            Ok(migrated) => (migrated, warnings),
            Err(_) => (text.to_string(), Vec::new()),
        }
    }
}

/// Decode and validate the history snapshot, if the backup carries one.
/// A redacted backup carrying history is refused outright: redacted
/// exports never produce one, so its presence means the file was assembled
/// by hand and its provenance is unknown.
fn validated_history_db(
    backup: &Backup,
    redacted_restore: bool,
) -> Result<Option<Vec<u8>>, String> {
    let Some(snapshot) = &backup.history_db else {
        return Ok(None);
    };
    if redacted_restore {
        return Err(
            "backup is redacted (or carries masked placeholders) but carries a history.db snapshot; refusing to restore history from a redacted backup"
                .to_string(),
        );
    }
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&snapshot.base64)
        .map_err(|e| format!("history.db snapshot is not valid base64: {e}"))?;
    if bytes.len() != snapshot.bytes {
        return Err(format!(
            "history.db snapshot is {} bytes, manifest says {}",
            bytes.len(),
            snapshot.bytes
        ));
    }
    let (history_rows, audit_rows) =
        crate::history::validate_history_db_bytes(&bytes)?;
    if history_rows != snapshot.history_rows || audit_rows != snapshot.audit_rows {
        return Err(format!(
            "history.db snapshot row counts ({history_rows} history,              {audit_rows} audit) do not match the manifest ({} history,              {} audit)",
            snapshot.history_rows, snapshot.audit_rows
        ));
    }
    Ok(Some(bytes))
}

/// Header + entry checks, then per-document validation.
/// `(plan, skipped-absent, deleted-absent, history bytes, warnings)`.
type ValidatedRestore = (
    Vec<(&'static str, String)>,
    Vec<String>,
    Vec<String>,
    Option<Vec<u8>>,
    Vec<String>,
);

fn is_placeholder(value: &str) -> bool {
    value.contains("****") || value.contains("\u{2022}\u{2022}") || value == "[redacted]"
}

fn clear_placeholder_fields(
    object: &mut serde_json::Map<String, serde_json::Value>,
    fields: &[&str],
) -> bool {
    let mut hit = false;
    for field in fields {
        if object
            .get(*field)
            .and_then(|v| v.as_str())
            .is_some_and(is_placeholder)
        {
            object.insert(field.to_string(), serde_json::Value::Null);
            hit = true;
        }
    }
    hit
}

/// Clear every placeholder string leaf in a credential
/// context's whole subtree, mirroring export's
/// `mask_credential_value_named` (which masks every string leaf
/// under a credential-shaped key or in a credential pair's value
/// slots, however deeply nested in arrays/objects). Only
/// placeholder leaves null; other leaves, numbers and booleans
/// keep their type and value.
fn clear_placeholder_value(value: &mut serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(raw) if is_placeholder(raw) => {
            *value = serde_json::Value::Null;
            true
        }
        serde_json::Value::Array(rows) => {
            let mut hit = false;
            for row in rows {
                hit |= clear_placeholder_value(row);
            }
            hit
        }
        serde_json::Value::Object(object) => {
            let mut hit = false;
            for slot in object.values_mut() {
                hit |= clear_placeholder_value(slot);
            }
            hit
        }
        _ => false,
    }
}

fn clear_placeholder_recursive(value: &mut serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(object) => {
            let mut hit = false;
            // Mirror export's object-level pair step
            // (`redact_credential_shaped`): neither `name` nor
            // `value` is credential-shaped by itself, so a
            // `{name: "X-Signature", value: "ab****"}` pair's
            // placeholder rode restore verbatim. Every duplicate
            // value slot (`value`/`val`/`content`, compound
            // `header_value`, …) is a credential slot, and its
            // whole subtree clears like export masked it. A pair
            // whose name is not credential-shaped is ordinary
            // data and stays untouched.
            let pair_value_keys: Vec<String> = crate::credential_pair_values(object)
                .map(|(_, value_keys)| value_keys)
                .unwrap_or_default();
            for value_key in &pair_value_keys {
                if let Some(slot) = object.get_mut(value_key) {
                    hit |= clear_placeholder_value(slot);
                }
            }
            for (key, slot) in object.iter_mut() {
                if pair_value_keys.contains(key) {
                    continue;
                }
                if crate::credential_shaped_name(key) {
                    // Whole subtree, not just a direct string:
                    // `api_token: ["ab****"]` and
                    // `auth: {inner: "ab****"}` were masked leaf
                    // by leaf on export, so every placeholder
                    // leaf clears on restore.
                    hit |= clear_placeholder_value(slot);
                } else {
                    hit |= clear_placeholder_recursive(slot);
                }
            }
            hit
        }
        serde_json::Value::Array(rows) => {
            let mut hit = false;
            for row in rows {
                hit |= clear_placeholder_recursive(row);
            }
            hit
        }
        _ => false,
    }
}

/// Neutralize masked placeholders in one document before it goes live:
/// placeholder API keys/connections/proxies are disabled, placeholder
/// secrets are cleared, masked headers are dropped, and the redacted
/// system prompt becomes empty. Returns warnings for the report.
fn sanitize_placeholders(name: &str, text: &str) -> Result<(String, Vec<String>), String> {
    if name == "custom-system-prompt.txt" {
        if text.trim() == "[redacted]" {
            return Ok((
                String::new(),
                vec!["custom-system-prompt.txt: redacted placeholder cleared".into()],
            ));
        }
        return Ok((text.to_string(), Vec::new()));
    }
    let mut value: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => return Ok((text.to_string(), Vec::new())),
    };
    let mut warnings = Vec::new();
    match name {
        "api-keys.json" => {
            if let Some(rows) = value.as_array_mut() {
                let mut disabled = 0usize;
                for row in rows {
                    if let Some(object) = row.as_object_mut() {
                        if object
                            .get("key")
                            .and_then(|v| v.as_str())
                            .is_some_and(is_placeholder)
                        {
                            object.insert("enabled".into(), serde_json::json!(false));
                            disabled += 1;
                        }
                    }
                }
                if disabled > 0 {
                    warnings.push(format!(
                        "api-keys.json: {disabled} placeholder key(s) restored disabled; rotate or re-enter them before enabling"
                    ));
                }
            }
        }
        "provider-connections.json" => {
            if let Some(rows) = value.as_array_mut() {
                let mut disabled = 0usize;
                for row in rows {
                    if let Some(object) = row.as_object_mut() {
                        let mut hit = clear_placeholder_fields(
                            object,
                            &["api_key", "apiKey", "proxy_url", "proxyUrl", "username", "password",],
                        );
                        if let Some(oauth) = object
                            .get_mut("oauth")
                            .and_then(|v| v.as_object_mut())
                        {
                            hit |= clear_placeholder_fields(
                                oauth,
                                &[
                                    "access_token", "accessToken", "refresh_token",
                                    "refreshToken", "id_token", "idToken",
                                ],
                            );
                            // `oauth` is credential-shaped, so a
                            // redacted export masks every leaf;
                            // no placeholder leaf goes live.
                            for slot in oauth.values_mut() {
                                if slot.as_str().is_some_and(is_placeholder) {
                                    *slot = serde_json::Value::Null;
                                    hit = true;
                                }
                            }
                        }
                        if hit {
                            object.insert("enabled".into(), serde_json::json!(false));
                            disabled += 1;
                        }
                    }
                }
                if disabled > 0 {
                    warnings.push(format!(
                        "provider-connections.json: {disabled} connection(s) with placeholder secrets restored disabled with secrets cleared"
                    ));
                }
            }
        }
        "provider-connection-extras.json" => {
            if let Some(object) = value.as_object_mut() {
                let mut dropped = 0usize;
                for extras in object.values_mut() {
                    if let Some(headers) = extras
                        .get_mut("headers")
                        .and_then(|v| v.as_array_mut())
                    {
                        let before = headers.len();
                        headers.retain(|h| {
                            !h.get("value")
                                .and_then(|v| v.as_str())
                                .is_some_and(is_placeholder)
                        });
                        dropped += before - headers.len();
                    }
                }
                if dropped > 0 {
                    warnings.push(format!(
                        "provider-connection-extras.json: {dropped} masked header(s) dropped"
                    ));
                }
            }
        }
        "proxies.json" => {
            if let Some(rows) = value
                .get_mut("proxies")
                .and_then(|v| v.as_array_mut())
            {
                let mut disabled = 0usize;
                for row in rows {
                    if let Some(object) = row.as_object_mut() {
                        let mut hit = clear_placeholder_fields(
                            object,
                            &["username", "password", "relay_token", "relayToken"],
                        );
                        if let Some(url) = object
                            .get("url")
                            .and_then(|v| v.as_str())
                            .filter(|url| is_placeholder(url))
                        {
                            let stripped =
                                sanitize_url_for_redaction(url).replacen("****@", "", 1);
                            object.insert("url".into(), serde_json::json!(stripped));
                            hit = true;
                        }
                        if hit {
                            object.insert("enabled".into(), serde_json::json!(false));
                            disabled += 1;
                        }
                    }
                }
                if disabled > 0 {
                    warnings.push(format!(
                        "proxies.json: {disabled} proxy(ies) with placeholder secrets restored disabled with secrets cleared"
                    ));
                }
            }
        }
        "settings.json" => {
            if let Some(proxy_defaults) = value
                .get_mut("proxy_defaults")
                .and_then(|v| v.as_object_mut())
            {
                if clear_placeholder_fields(proxy_defaults, &["egress_proxy_url", "egressProxyUrl"])
                {
                    warnings.push(
                        "settings.json: placeholder egress proxy cleared".into()
                    );
                }
            }
            // Redacted exports from older builds nulled this boolean
            // (its name contains "apikey"), which the settings
            // validator rejects: repair it to the safe default so
            // those backups restore instead of 400ing.
            if let Some(security) = value
                .get_mut("security")
                .and_then(|v| v.as_object_mut())
            {
                if security
                    .get("show_full_api_keys")
                    .is_some_and(|v| v.is_null())
                {
                    security.insert(
                        "show_full_api_keys".into(),
                        serde_json::json!(false)
                    );
                    warnings.push(
                        "settings.json: redacted show_full_api_keys repaired to false".into(),
                    );
                }
            }
        }
        "dashboard-auth.json" => {
            if let Some(object) = value.as_object_mut() {
                let placeholder = object
                    .get("redacted_placeholder")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                    || object
                        .get("password_sha256")
                        .and_then(|v| v.as_str())
                        .is_some_and(|h| h.len() == 64 && h.chars().all(|c| c == '0'))
                    || object
                        .get("salt")
                        .and_then(|v| v.as_str())
                        .is_some_and(is_placeholder);
                if placeholder {
                    object.insert("redacted_placeholder".into(), serde_json::json!(true));
                    warnings.push(
                        "dashboard-auth.json: redacted placeholder password installed; login is locked until `omniroute reset-password` or OMNIROUTE_ADMIN_PASSWORD is set"
                            .into(),
                    );
                }
            }
        }
        "secret-redaction.json" => {
            // Legacy redacted exports nulled credential-shaped names
            // regardless of type: `categories.passwords: null` (a
            // boolean) and counter entries like `counters.password:
            // null` made the whole backup unrestorable. Repair nulls
            // to the config defaults; non-null values are untouched,
            // and no credential is invented (this document holds
            // settings/counters only).
            //
            // Placeholder clearing runs here, before the repair
            // below, instead of in the final pass (which therefore
            // keeps excluding this document): export redacts this
            // document with the generic credential walk, so a
            // masked pair/credential subtree in an unknown field
            // must not go live, and a placeholder parked in a
            // known typed field (`categories.passwords: "pa****"`,
            // `counters.password: "pa****"`) first nulls, then
            // the repair defaults/drops it, so the owner
            // validator (`validate_config_document`: serde
            // defaults, unknown fields ignored, mode/storage/
            // ttl/label checked) accepts the result. Clearing
            // only in the final pass would leave those nulls
            // unrepaired and the backup unrestorable. Known
            // non-credential strings (`mode`, `storage`,
            // `label_style`) are untouched and still validated.
            let mut repaired = 0usize;
            if clear_placeholder_recursive(&mut value) {
                repaired += 1;
            }
            let defaults = serde_json::to_value(
                crate::server::secret_redaction::SecretRedactionConfig::default(),
            )
            .unwrap_or(serde_json::Value::Null);
            if let (Some(object), Some(default_object)) =
                (value.as_object_mut(), defaults.as_object())
            {
                for (key, slot) in object.iter_mut() {
                    if let Some(default) =
                        default_object.get(key).filter(|_| slot.is_null())
                    {
                        *slot = default.clone();
                        repaired += 1;
                    }
                }
                if let (Some(categories), Some(default_categories)) = (
                    object.get_mut("categories").and_then(|v| v.as_object_mut()),
                    default_object.get("categories").and_then(|v| v.as_object()),
                ) {
                    for (key, slot) in categories.iter_mut() {
                        if let Some(default) =
                            default_categories.get(key).filter(|_| slot.is_null())
                        {
                            *slot = default.clone();
                            repaired += 1;
                        }
                    }
                }
                if let Some(counters) =
                    object.get_mut("counters").and_then(|v| v.as_object_mut())
                {
                    let before = counters.len();
                    counters.retain(|_, v| v.as_u64().is_some());
                    repaired += before - counters.len();
                }
                if let Some(overrides) =
                    object.get_mut("overrides").and_then(|v| v.as_object_mut())
                {
                    let before = overrides.len();
                    overrides.retain(|_, v| v.is_object());
                    repaired += before - overrides.len();
                }
            }
            if repaired > 0 {
                warnings.push(format!(
                    "secret-redaction.json: {repaired} redacted null field(s) repaired to defaults"
                ));
            }
        }
        "selection-affinity.json" => {
            // Legacy redacted exports masked the `_tokens`
            // counters and pin account keys as credentials; the
            // generic placeholder clearing then nulled them and
            // the u64/String validator refused the backup.
            // Repair known fields to inert defaults (counters 0,
            // identity empty, placeholder-keyed pins dropped);
            // unknown fields get the recursive clearing. No
            // credential is invented: this document holds pins
            // and counters only.
            let mut repaired = 0usize;
            if let Some(pins) = value.get_mut("pins").and_then(|v| v.as_object_mut()) {
                let before = pins.len();
                pins.retain(|key, _| !is_placeholder(key));
                repaired += before - pins.len();
                for pin in pins.values_mut() {
                    if let Some(pin) = pin.as_object_mut() {
                        for field in ["account_key", "group"] {
                            if pin.get(field).is_some_and(|v| {
                                v.is_null() || v.as_str().is_some_and(is_placeholder)
                            }) {
                                pin.insert(field.to_string(), serde_json::json!(""));
                                repaired += 1;
                            }
                        }
                        for field in ["est_prefix_tokens", "created_ms", "last_seen_ms", "hits"]
                        {
                            if pin.get(field).is_some_and(|v| {
                                v.is_null() || v.as_str().is_some_and(is_placeholder)
                            }) {
                                pin.insert(field.to_string(), serde_json::json!(0));
                                repaired += 1;
                            }
                        }
                    }
                }
            }
            if let Some(stats) = value.get_mut("stats").and_then(|v| v.as_object_mut()) {
                for field in SELECTION_AFFINITY_STATS_COUNTERS {
                    if stats.get(*field).is_some_and(|v| {
                        v.is_null() || v.as_str().is_some_and(is_placeholder)
                    }) {
                        stats.insert(field.to_string(), serde_json::json!(0));
                        repaired += 1;
                    }
                }
                if let Some(counts) = stats
                    .get_mut("reason_counts")
                    .and_then(|v| v.as_object_mut())
                {
                    let before = counts.len();
                    counts.retain(|_, v| v.as_u64().is_some());
                    repaired += before - counts.len();
                }
            }
            if clear_placeholder_recursive(&mut value) {
                repaired += 1;
            }
            if repaired > 0 {
                warnings.push(format!(
                    "selection-affinity.json: {repaired} redacted placeholder field(s) repaired or dropped"
                ));
            }
        }
        "opencode-free-sessions.json" => {
            // Masked session ids must never go live: a placeholder
            // warm id would be sent upstream as a real session.
            // Drop every placeholder memo/warm/refusal entry.
            let mut dropped = 0usize;
            if let Some(memo) = value.get_mut("memo").and_then(|v| v.as_object_mut()) {
                let before = memo.len();
                memo.retain(|hash, entry| {
                    !is_placeholder(hash)
                        && !entry
                            .get("session")
                            .and_then(|v| v.as_str())
                            .is_some_and(is_placeholder)
                });
                dropped += before - memo.len();
            }
            if let Some(warm) = value.get_mut("warm").and_then(|v| v.as_object_mut()) {
                for ids in warm.values_mut() {
                    if let Some(ids) = ids.as_array_mut() {
                        let before = ids.len();
                        ids.retain(|id| !id.as_str().is_some_and(is_placeholder));
                        dropped += before - ids.len();
                    }
                }
            }
            if let Some(refusals) =
                value.get_mut("warm_refusals").and_then(|v| v.as_object_mut())
            {
                for lane in refusals.values_mut() {
                    if let Some(lane) = lane.as_object_mut() {
                        let before = lane.len();
                        lane.retain(|id, _| !is_placeholder(id));
                        dropped += before - lane.len();
                    }
                }
            }
            // Unknown/future shapes (e.g. future_field.session) get
            // the same recursive placeholder clearing as every
            // other document; the known shapes above are dropped
            // whole instead of nulled.
            if clear_placeholder_recursive(&mut value) {
                dropped += 1;
            }
            if dropped > 0 {
                warnings.push(format!(
                    "opencode-free-sessions.json: {dropped} placeholder session entr(ies) dropped"
                ));
            }
        }
        _ => {
            if clear_placeholder_recursive(&mut value) {
                warnings.push(format!(
                    "{name}: placeholder credential field(s) cleared"
                ));
            }
        }
    }
    // Unknown/future credential fields in a document that does
    // restore (settings above all): a masked placeholder must not
    // go live just because its field name is new. Credential
    // documents are preserved whole by a redacted restore;
    // secret-redaction already ran the same clearing in its own
    // arm, before its null repair (see there), and sessions
    // have their own shape handling.
    if !CREDENTIAL_DOCUMENTS.contains(&name)
        && name != "secret-redaction.json"
        && clear_placeholder_recursive(&mut value)
    {
        warnings.push(format!("{name}: placeholder credential field(s) cleared"));
    }
    if warnings.is_empty() {
        Ok((text.to_string(), warnings))
    } else {
        Ok((finish_redaction(&value)?, warnings))
    }
}

/// Dry-run attribution for combo strategies and references: a
/// legacy strategy name (`auto` above all), an unknown strategy,
/// a legacy auto-router step, and a nested `combo/<name>` step
/// whose combo this backup does not carry are each named with the
/// combo that owns them, so the preview says what routing will
/// actually do instead of a bare `would_write: combos.json`.
/// Stored spellings are not rewritten (legacy names are honoured
/// at routing time); this is disclosure, not migration.
fn combo_document_warnings(text: &str) -> Vec<String> {
    let Ok(rows) = serde_json::from_str::<
        Vec<crate::server::combos_admin::ManagedCombo>
    >(text) else {
        return Vec::new();
    };
    let names: std::collections::HashSet<&str> =
        rows.iter().map(|row| row.name.trim()).collect();
    let mut warnings = Vec::new();
    for row in &rows {
        if let Some(strategy) = row
            .strategy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(canonical) =
                crate::router::combo::legacy_strategy_migration(strategy)
            {
                warnings.push(format!(
                    "combos.json: combo '{}' strategy \"{strategy}\" is a legacy name; routing honours it as \"{canonical}\"",
                    row.name
                ));
            } else if !crate::router::combo::is_known_strategy(strategy) {
                warnings.push(format!(
                    "combos.json: combo '{}' has unknown strategy \"{strategy}\"; naming this combo fails explicitly and nested ordering falls back to \"priority\" until it is fixed",
                    row.name
                ));
            }
        }
        let steps: Vec<&str> = row
            .targets
            .iter()
            .map(|target| target.target.as_str())
            .chain(row.providers.iter().map(String::as_str))
            .chain(row.models.iter().map(String::as_str))
            .collect();
        let mut seen = std::collections::HashSet::new();
        for step in steps {
            let step = step.trim().split('=').next().unwrap_or(step).trim();
            if !seen.insert(step) {
                continue;
            }
            let bare = step.strip_prefix("combo/").unwrap_or(step);
            if let Some(canonical) =
                crate::router::combo::canonical_auto_name(bare)
            {
                if bare != canonical {
                    warnings.push(format!(
                        "combos.json: combo '{}' step \"{step}\" is a legacy auto-router name; routing honours it as \"{canonical}\"",
                        row.name
                    ));
                }
            } else if step.starts_with("combo/")
                && !names.contains(bare)
            {
                warnings.push(format!(
                    "combos.json: combo '{}' nested step \"{step}\" names a combo this backup does not carry; the step is skipped unless that combo exists on this host",
                    row.name
                ));
            }
        }
    }
    warnings
}

fn validated_documents(
    backup: &Backup,
    allow_redacted: bool,
    host: HostAuthState,
) -> Result<ValidatedRestore, String> {
    backup.check_provenance()?;
    let mut present: Vec<(&'static str, String)> = Vec::new();
    let mut absent: Vec<&'static str> = Vec::new();
    let mut skipped_absent = Vec::new();
    for tracked in TRACKED {
        let Some(entry) = backup.file(tracked.name) else {
            skipped_absent.push(tracked.name.to_string());
            continue;
        };
        if !entry.present {
            absent.push(tracked.name);
            continue;
        }
        let text = entry.json.as_deref().unwrap_or_default();
        present.push((tracked.name, text.to_string()));
    }
    // One computation, shared with every other gate: declared
    // mode or masked content in any document (extras headers mask
    // under `value`, settings egress as `http://****@host`, warm
    // ids as bare strings — a credential-key-shaped check missed
    // all three and a mode-flipped backup installed placeholders
    // as live credentials).
    let redacted_restore = backup.effectively_redacted();
    if redacted_restore && !allow_redacted {
        let secret_docs: Vec<&str> = present
            .iter()
            .map(|(name, _)| *name)
            .filter(|name| TRACKED.iter().any(|t| t.name == *name && t.secret))
            .collect();
        // A complete redacted restore is destructive even when no
        // secret document is present: absent documents are deleted
        // (secret-flagged ones included) and a pending history
        // restore is cleared. The present-only gate let exactly
        // that through without allow_redacted. Only a filtered
        // restore touching no secret document and deleting nothing
        // may proceed without the flag.
        if backup.complete || !secret_docs.is_empty() {
            let what = if secret_docs.is_empty() {
                "this complete backup".to_string()
            } else {
                format!("restoring {}", secret_docs.join(", "))
            };
            return Err(format!(
                "this backup was exported with secrets redacted; {what} would replace live \
                 credentials with masked placeholders, delete documents recorded absent, and \
                 clear any pending history restore. Pass allow_redacted=true to restore the \
                 non-credential documents (live credentials are preserved), or restore only the \
                 non-secret documents from a filtered backup.",
            ));
        }
    }
    let mut warnings = Vec::new();
    let missing: Vec<&str> = TRACKED
        .iter()
        .filter(|tracked|
            backup.document_state(tracked.name) == DocumentState::Missing)
        .map(|tracked| tracked.name)
        .collect();
    if !missing.is_empty() {
        warnings.push(format!(
            "documents not carried by this backup (missing, not absent) are left untouched: {}",
            missing.join(", ")
        ));
    }
    // A redacted restore never deletes or overwrites credential
    // documents, even with allow_redacted: placeholders are not
    // installed over live credentials, and present:false in a
    // shareable redacted backup is not an instruction to delete
    // them. They are skipped and named in the warnings.
    let mut deleted_absent = Vec::new();
    for name in absent {
        if !backup.complete {
            skipped_absent.push(name.to_string());
        } else if redacted_restore && CREDENTIAL_DOCUMENTS.contains(&name) {
            skipped_absent.push(name.to_string());
            warnings.push(format!(
                "{name}: recorded absent in a redacted backup; live credentials preserved, not deleted"
            ));
        } else {
            deleted_absent.push(name.to_string());
        }
    }
    if deleted_absent.iter().any(|n| n == "dashboard-auth.json") {
        // Host truth, not a canned fallback (Eli BLOCK6 B1): the
        // env pin re-applies over the deletion immediately, a
        // quarantine marker locks login, and only a host with
        // neither falls back to CHANGEME.
        warnings.push(
            match (host.env_pinned, host.quarantine_marker) {
                (true, _) => "dashboard-auth.json: recorded absent in this complete backup; the live \
                     dashboard password record will be deleted and existing sessions evicted, \
                     but OMNIROUTE_ADMIN_PASSWORD is set on this host and re-pins the dashboard \
                     password immediately (no CHANGEME fallback)",
                (false, true) => "dashboard-auth.json: recorded absent in this complete backup; the live \
                     dashboard password record will be deleted and existing sessions evicted, \
                     and a quarantined corrupt record beside it keeps dashboard login locked \
                     until `omniroute reset-password` (no CHANGEME fallback)",
                (false, false) => "dashboard-auth.json: recorded absent in this complete backup; the live \
                     dashboard password record will be deleted, existing sessions evicted, \
                     and login will fall back to the loopback-only CHANGEME default until \
                     a new password is set",
            }
            .to_string(),
        );
    }
    let mut raw_plan: Vec<(&'static str, String)> = Vec::new();
    for (name, text) in present {
        if redacted_restore && CREDENTIAL_DOCUMENTS.contains(&name) {
            skipped_absent.push(name.to_string());
            warnings.push(format!(
                "{name}: credential document in a redacted backup; live credentials preserved, placeholders not installed"
            ));
            continue;
        }
        raw_plan.push((name, text));
    }
    let mut plan = Vec::new();
    for (name, text) in raw_plan {
        let (text, mut migration_warnings) = if name == "settings.json" {
            migrate_settings_document(&text)
        } else {
            (text, Vec::new())
        };
        warnings.append(&mut migration_warnings);
        let (text, mut doc_warnings) = if allow_redacted || redacted_restore {
            sanitize_placeholders(name, &text)
                .map_err(|e| format!("refusing to restore {name}: {e}"))?
        } else {
            (text, Vec::new())
        };
        warnings.append(&mut doc_warnings);
        validate_document(name, &text)
            .map_err(|e| format!("refusing to restore {name}: {e}"))?;
        if name == "combos.json" {
            warnings.extend(combo_document_warnings(&text));
        }
        plan.push((name, text));
    }
    if host.env_pinned && plan.iter().any(|(name, _)| *name == "dashboard-auth.json") {
        warnings.push(
            "dashboard-auth.json: OMNIROUTE_ADMIN_PASSWORD is set on this host and \
             re-pins the dashboard password immediately after restore, overriding \
             the restored password record"
                .to_string(),
        );
    }
    let history_db = validated_history_db(backup, redacted_restore)?;
    Ok((plan, skipped_absent, deleted_absent, history_db, warnings))
}

/// Does this document carry masked-placeholder secrets, whatever
/// key they hide under? Any mask marker in any string or key
/// counts: extras headers mask under `value`, the settings egress
/// URL masks as `http://****@host`, warm session ids mask as bare
/// array strings and map keys — a credential-key-shaped check
/// missed all three, so flipping `mode` to `"full"` installed the
/// placeholders. A legit value containing `****` in a backup is
/// treated as redacted (fail closed: allow_redacted + credential
/// preservation), never installed blind.
fn document_carries_masked_secret(text: &str) -> bool {
    // Redaction's context-aware check too (trimmed `[redacted]`
    // under a credential/url/header context); the any-marker walk
    // below is the wider net, this keeps the two from diverging.
    if crate::server::secret_redaction::document_carries_masked_secret(text) {
        return true;
    }
    fn marked(value: &str) -> bool {
        value.contains("****")
            || value.contains("\u{2022}\u{2022}")
            || value == "[redacted]"
    }
    fn walk(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::Object(object) => object.iter().any(|(key, slot)| {
                marked(key)
                    || (key == "redacted_placeholder"
                        && slot.as_bool().unwrap_or(false))
                    || walk(slot)
            }),
            serde_json::Value::Array(rows) => rows.iter().any(walk),
            serde_json::Value::String(v) => marked(v),
            _ => false,
        }
    }
    if text.trim() == "[redacted]" {
        return true;
    }
    serde_json::from_str::<serde_json::Value>(text)
        .map(|v| walk(&v))
        .unwrap_or(false)
}

/// Replace an imported settings document's CORS allowlist — and its
/// built-in free-lane opt-in — with the local ones (defaults when there is
/// no local document). An import must neither widen browser access nor
/// switch on egress to opencode.ai the operator never opted into here.
/// Returns the imported text unchanged when both already agree.
fn strip_imported_cors_origins(
    imported: &str,
    local: Option<&str>
) -> Result<String, String> {
    let mut doc: serde_json::Value = serde_json::from_str(imported)
        .map_err(|e| format!("invalid settings document: {e}"))?;
    let default_security =
        serde_json::json!({"cors_allowed_origins": [], "show_full_api_keys": false});
    let local_security = local
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .and_then(|doc| doc.get("security").cloned())
        .unwrap_or_else(|| default_security.clone());
    let default_free_lane = serde_json::json!({"enabled": null});
    let local_free_lane = local
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .and_then(|doc| doc.get("free_lane").cloned())
        .unwrap_or_else(|| default_free_lane.clone());
    // An absent group means the defaults; materialising it would rewrite
    // an otherwise byte-identical document.
    if doc.get("security").unwrap_or(&default_security) == &local_security
        && doc.get("free_lane").unwrap_or(&default_free_lane) == &local_free_lane
    {
        return Ok(imported.to_string());
    }
    if let Some(object) = doc.as_object_mut() {
        object.insert("security".to_string(), local_security);
        object.insert("free_lane".to_string(), local_free_lane);
    }
    serde_json::to_string_pretty(&doc)
        .map_err(|e| format!("could not re-serialise settings document: {e}"))
}

/// Restore a backup over `data_dir`.
///
/// Every document is validated *before* any write, so a backup that fails
/// validation cannot half-apply. The current bytes of every document about
/// to change are snapshotted first; if a write fails part-way, the documents
/// already written are rolled back to those bytes (or removed if they did
/// not exist), so the directory is not left as a mixture of old and new.
///
/// `allow_redacted` must be true for a backup whose credentials are masked;
/// otherwise the restore is refused, because writing `sk****` over a real key
/// would destroy a credential silently.
pub fn restore(
    data_dir: &Path,
    backup: &Backup,
    allow_redacted: bool,
) -> Result<RestoreReport, String> {
    restore_with_session_file(data_dir, backup, allow_redacted, None)
}

pub fn restore_with_session_file(
    data_dir: &Path,
    backup: &Backup,
    allow_redacted: bool,
    session_file: Option<&str>,
) -> Result<RestoreReport, String> {
    restore_with_host_state(
        data_dir,
        backup,
        allow_redacted,
        session_file,
        HostAuthState::default(),
    )
}

/// [`restore_with_session_file`] with this host's auth state, so
/// the restore report's dashboard-auth warning matches the
/// preview the operator confirmed.
pub fn restore_with_host_state(
    data_dir: &Path,
    backup: &Backup,
    allow_redacted: bool,
    session_file: Option<&str>,
    host: HostAuthState,
) -> Result<RestoreReport, String> {
    restore_with_writer(
        data_dir,
        backup,
        allow_redacted,
        session_file,
        host,
        &crate::write_secret_file,
    )
}

/// [`restore`] with the file writer injected, so tests can fail a write
/// part-way through and prove the rollback instead of hoping the filesystem
/// cooperates.
fn restore_with_writer(
    data_dir: &Path,
    backup: &Backup,
    allow_redacted: bool,
    session_file: Option<&str>,
    host: HostAuthState,
    write_file: &dyn Fn(&Path, &str) -> std::io::Result<()>,
) -> Result<RestoreReport, String> {
    let session_path = session_document_path(data_dir, session_file)?;
    let doc_path = |name: &str| -> std::path::PathBuf {
        if name == SESSION_DOCUMENT {
            session_path.clone()
        } else {
            data_dir.join(name)
        }
    };
    let _io_guard = backup_io_lock();
    // Restore replaces the provenance document wholesale: serialize
    // against onboarding load-modify-save so neither side is lost.
    let _provenance_guard =
        crate::server::free_catalog_admin::onboarding_provenance_lock();
    let (plan, skipped_absent, deleted_absent, history_db, mut warnings) =
        validated_documents(backup, allow_redacted, host)?;

    // Snapshot any previously staged history restore before writing
    // anything, like the document originals below. A pending path
    // that exists but cannot be read as a regular file (FIFO,
    // directory, permissions) refuses the restore: treating it as
    // absent would suppress the retain/clear warnings, let a
    // staging-failure rollback delete a file this restore never
    // created, and (filtered restore) leave a FIFO that boot
    // would read as the empty-file deletion tombstone.
    let pending = data_dir.join(crate::history::PENDING_RESTORE_FILE);
    let prior_pending = match crate::read_regular_file(&pending) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(format!(
                "refusing to restore: staged history.db restore ({}) could not be read ({e}); remove or repair it first",
                pending.display()
            ))
        }
    };

    // ── snapshot current state before writing anything ───────────────────
    // `original: None` means the file does not exist yet, so rolling back
    // means removing the file this restore created.
    struct PlannedWrite {
        name: String,
        text: Option<String>,
        original: Option<String>,
    }
    let mut writes: Vec<PlannedWrite> = Vec::new();
    let mut unchanged = Vec::new();
    for (name, text) in plan {
        let path = doc_path(name);
        let original = match crate::read_regular_file_to_string(&path) {
            Ok(existing) => Some(existing),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            // Unreadable (a directory in the way, permissions): we could
            // neither compare nor roll back, so refuse before any write
            // rather than discover it half-way through.
            Err(e) => {
                return Err(format!(
                    "refusing to restore {name}: current document could not be read ({e})"
                ))
            }
        };
        // The CORS allowlist never travels with an import: a restored
        // document must not widen browser access to this gateway. The
        // locally configured list (if any) stays; the imported one is
        // stripped. Re-serialise only when that changes the document, so
        // an untouched settings file still restores byte-for-byte.
        let text = if name == "settings.json" {
            strip_imported_cors_origins(&text, original.as_deref())?
        } else {
            text
        };
        if original.as_deref() == Some(text.as_str()) {
            unchanged.push(name.to_string());
            continue;
        }
        writes.push(PlannedWrite {
            name: name.to_string(),
            text: Some(text),
            original,
        });
    }
    for name in &deleted_absent {
        let path = doc_path(name);
        let original = match crate::read_regular_file_to_string(&path) {
            Ok(existing) => Some(existing),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(format!(
                    "refusing to restore {name}: current document could not be read ({e})"
                ))
            }
        };
        if original.is_none() {
            unchanged.push(name.clone());
            continue;
        }
        writes.push(PlannedWrite {
            name: name.clone(),
            text: None,
            original,
        });
    }

    // ── write, rolling back on failure ────────────────────────────────────
    let mut written: Vec<&PlannedWrite> = Vec::new();
    for write in &writes {
        let path = doc_path(&write.name);
        let result = match &write.text {
            Some(text) => write_file(&path, text),
            None => std::fs::remove_file(&path),
        };
        if let Err(e) = result {
            let mut message = format!("writing {} failed: {e}", write.name);
            let mut rollback_errors = Vec::new();
            for done in written.iter().rev() {
                let done_path = doc_path(&done.name);
                let rolled = match &done.original {
                    Some(original) => write_file(&done_path, original),
                    None => std::fs::remove_file(&done_path),
                };
                if let Err(re) = rolled {
                    rollback_errors.push(format!("{}: {re}", done.name));
                }
            }
            if rollback_errors.is_empty() {
                if !written.is_empty() {
                    message.push_str("; already-written documents were rolled back");
                }
            } else {
                message.push_str(&format!(
                    "; rollback also failed for {}",
                    rollback_errors.join(", ")
                ));
            }
            return Err(message);
        }
        written.push(write);
    }

    // History last: if staging fails, the documents roll back too,
    // so a restore never half-applies. What happens to a pending
    // staged restore depends on what this backup is:
    // - carries a snapshot: stage it (replaces any prior pending);
    // - complete full, no snapshot: the source had no database, so
    //   stage its deletion — retaining the live database (or a
    //   prior pending snapshot) would mix two backups;
    // - complete redacted: live history is preserved by design, so
    //   a prior pending snapshot is cleared rather than applied
    //   over this restore on the next boot;
    // - filtered: history was not selected, so a prior pending
    //   snapshot stays — but say so, never silently.
    // The same computation preview/dry-run report.
    let action = backup.history_action();
    debug_assert_eq!(history_db.is_some(), action == HistoryAction::StageSnapshot);
    let mut history_db_pending_restart = false;
    match action {
        HistoryAction::RetainPending => {
            if prior_pending.is_some() {
                warnings.push(
                    "a previously staged history.db restore is still pending and will replace the live database on the next restart (this filtered restore did not select history.db)"
                        .to_string(),
                );
            }
        }
        action => {
            let staged = match action {
                HistoryAction::StageSnapshot => crate::history::stage_pending_restore(
                    data_dir,
                    history_db.as_deref().unwrap_or_default(),
                ),
                HistoryAction::StageDeletion =>
                    crate::history::stage_pending_deletion(data_dir),
                HistoryAction::ClearPending =>
                    match std::fs::remove_file(&pending) {
                        Ok(()) => Ok(()),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(e) => Err(e),
                    },
                HistoryAction::RetainPending => unreachable!(),
            };
            if let Err(e) = staged {
                let mut rollback_errors = Vec::new();
                for done in written.iter().rev() {
                    let done_path = doc_path(&done.name);
                    let rolled = match &done.original {
                        Some(original) => write_file(&done_path, original),
                        None => std::fs::remove_file(&done_path),
                    };
                    if let Err(re) = rolled {
                        rollback_errors.push(format!("{}: {re}", done.name));
                    }
                }
                // Restore any previously staged snapshot the failed
                // write may have clobbered (empty bytes = tombstone).
                match &prior_pending {
                    Some(prior) => {
                        let _ = crate::history::stage_pending_restore(data_dir, prior);
                    }
                    None => {
                        let _ = std::fs::remove_file(&pending);
                    }
                }
                let mut message = format!("staging history.db restore failed: {e}");
                if !written.is_empty() && rollback_errors.is_empty() {
                    message.push_str("; already-written documents were rolled back");
                } else if !rollback_errors.is_empty() {
                    message.push_str(&format!(
                        "; rollback also failed for {}",
                        rollback_errors.join(", ")
                    ));
                }
                return Err(message);
            }
            match action {
                HistoryAction::StageSnapshot => history_db_pending_restart = true,
                HistoryAction::StageDeletion => {
                    history_db_pending_restart = true;
                    warnings.push(
                        "history.db absent in this complete full backup: live request history and audit will be deleted on the next restart"
                            .to_string(),
                    );
                }
                HistoryAction::ClearPending => {
                    if prior_pending.is_some() {
                        warnings.push(
                            "a previously staged history.db restore was cleared: a complete redacted restore preserves live history"
                                .to_string(),
                        );
                    }
                }
                HistoryAction::RetainPending => unreachable!(),
            }
        }
    }

    let mut would_delete = deleted_absent.clone();
    match action {
        HistoryAction::StageDeletion => {
            would_delete.push(HISTORY_DB_DOCUMENT.to_string());
            if prior_pending.is_some() {
                would_delete.push(crate::history::PENDING_RESTORE_FILE.to_string());
            }
        }
        HistoryAction::ClearPending if prior_pending.is_some() => {
            would_delete.push(crate::history::PENDING_RESTORE_FILE.to_string());
        }
        _ => {}
    }
    Ok(RestoreReport {
        declared_mode: backup.mode.clone(),
        effectively_redacted: backup.effectively_redacted(),
        complete: backup.complete,
        history_included: backup.history_db.is_some(),
        omissions: backup.omissions(),
        would_delete,
        written: written
            .iter()
            .filter(|w| w.text.is_some())
            .map(|w| w.name.clone())
            .collect(),
        skipped_absent,
        deleted_absent: written
            .iter()
            .filter(|w| w.text.is_none())
            .map(|w| w.name.clone())
            .collect(),
        warnings,
        unchanged,
        history_db_pending_restart,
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
        // Present/absent must agree with the content: an absent entry
        // carrying bytes is ambiguous (restore it or skip it?), and a
        // present entry without bytes has nothing to restore. Refuse both
        // instead of guessing.
        if !entry.present && entry.json.is_some() {
            return Err(format!(
                "backup document \"{}\" is marked absent but carries content; refusing to guess",
                entry.name
            ));
        }
        if entry.present && entry.json.is_none() {
            return Err(format!(
                "backup document \"{}\" is marked present but carries no content",
                entry.name
            ));
        }
    }
    Ok(())
}

fn validate_document(name: &str, text: &str) -> Result<(), String> {
    match name {
        "settings.json" => {
            let raw: serde_json::Value = serde_json::from_str(text)
                .map_err(|e| format!("invalid settings document: {e}"))?;
            if !raw.is_object() {
                return Err("invalid settings document: expected a JSON object".to_string());
            }
            let doc: crate::server::settings::Settings = serde_json::from_value(raw)
                .map_err(|e| format!("invalid settings document: {e}"))?;
            if doc.schema_version > 1 {
                return Err(format!(
                    "invalid settings document: schema_version {} is newer than this build understands (1); refusing to downgrade it",
                    doc.schema_version
                ));
            }
            let errors = crate::server::settings::Settings::validate(&doc);
            if errors.is_empty() {
                Ok(())
            } else {
                Err(errors.join("; "))
            }
        }
        "combos.json" => {
            let rows = serde_json::from_str::<Vec<crate::server::combos_admin::ManagedCombo>>(text)
                .map_err(|e| format!("invalid combos document: {e}"))?;
            if rows.len() > crate::server::combos_admin::MAX_MANAGED_COMBOS {
                return Err(format!(
                    "invalid combos document: {} combos exceeds the {} cap",
                    rows.len(),
                    crate::server::combos_admin::MAX_MANAGED_COMBOS
                ));
            }
            // Duplicate ids/names make PATCH/DELETE/routing ambiguous
            // (GAP6 G3); >1024-step combos must not enter through
            // restore either (validate_combo is the internal gate).
            let mut ids = std::collections::HashSet::new();
            let mut names = std::collections::HashSet::new();
            for row in &rows {
                if !row.id.trim().is_empty() && !ids.insert(row.id.as_str()) {
                    return Err(format!(
                        "invalid combos document: duplicate combo id '{}'",
                        row.id
                    ));
                }
                if !names.insert(row.name.trim()) {
                    return Err(format!(
                        "invalid combos document: duplicate combo name '{}'",
                        row.name.trim()
                    ));
                }
                // Cap gate only, not full validate_combo: legacy
                // stored combos (unknown strategy, removed fields)
                // must round-trip through their own backup; the
                // write path enforces the full rules on edit.
                let members = if !row.targets.is_empty() {
                    row.targets.len()
                } else {
                    row.providers.len() + row.models.len()
                };
                if members > crate::server::combos_admin::MAX_COMBO_TARGETS
                    || row.targets.len() > crate::server::combos_admin::MAX_COMBO_TARGETS
                    || row.providers.len() > crate::server::combos_admin::MAX_COMBO_TARGETS
                    || row.models.len() > crate::server::combos_admin::MAX_COMBO_TARGETS
                {
                    return Err(format!(
                        "invalid combos document: combo '{}' has {members} steps, over the {} cap",
                        row.name,
                        crate::server::combos_admin::MAX_COMBO_TARGETS
                    ));
                }
            }
            Ok(())
        }
        "quotas.json" => {
            // Owner validation, not parse-only: rows the quota
            // store would reject on save or salvage-drop at boot
            // (empty/duplicate provider, out-of-range cutoff/rpm/
            // concurrent, non-finite balance, oversized/control
            // names) fail inspect/dry-run here instead of
            // restoring and then degrading on reload.
            let rows = serde_json::from_str::<
                Vec<crate::server::combos_admin::QuotaOverride>,
            >(text)
            .map_err(|e| format!("invalid quotas document: {e}"))?;
            let mut seen = std::collections::HashSet::new();
            for row in &rows {
                row.validate()
                    .map_err(|e| format!("invalid quotas document: {e}"))?;
                if !seen.insert(row.provider.as_str()) {
                    return Err(format!(
                        "invalid quotas document: duplicate provider '{}'",
                        row.provider
                    ));
                }
            }
            Ok(())
        }
        "provider-connections.json" => {
            let rows = serde_json::from_str::<
                Vec<crate::server::providers_admin::ProviderConnection>,
            >(text)
            .map_err(|e| format!("invalid provider connections document: {e}"))?;
            let mut seen = std::collections::HashSet::new();
            for row in &rows {
                if row.provider.trim().is_empty() {
                    return Err("invalid provider connections document: empty provider".into());
                }
                if !row.id.is_empty() && !seen.insert(row.id.as_str()) {
                    return Err(format!(
                        "invalid provider connections document: duplicate id '{}'",
                        row.id
                    ));
                }
                if let Some(base) = row.base_url.as_deref().filter(|b| !b.trim().is_empty()) {
                    let policy = if row.enabled {
                        row.ssrf_policy()
                    } else {
                        crate::server::providers_admin::SsrfPolicy::AllowInternal
                    };
                    crate::server::providers_admin::validate_base_url(base, policy)
                        .map_err(|e| format!("invalid provider connections document: {e}"))?;
                }
                if let Some(token_url) = row.oauth.token_url() {
                    let policy = if row.enabled {
                        row.token_ssrf_policy()
                    } else {
                        crate::server::providers_admin::SsrfPolicy::AllowInternal
                    };
                    crate::server::providers_admin::validate_token_url(token_url, policy)
                        .map_err(|e| format!("invalid provider connections document: {e}"))?;
                }
                if row.chat_path.as_deref().is_some_and(|path| {
                    path.contains("..")
                        || path.contains('\\')
                        || path.chars().any(|c| c.is_control())
                }) {
                    return Err(
                        "invalid provider connections document: chat_path traversal".into()
                    );
                }
            }
            Ok(())
        }
        "provider-connection-extras.json" => {
            let rows = serde_json::from_str::<std::collections::HashMap<
                String,
                crate::server::providers_admin::ConnectionExtras>,>(text)
            .map_err(|e| format!("invalid connection extras document: {e}"))?;
            // A masked header value in a restore would overwrite the real
            // secret with its own mask, exactly as in the extras PUT.
            for extras in rows.values() {
                crate::server::providers_admin::reject_masked_header_values(&extras.headers)
                    .map_err(|e| format!("invalid connection extras document: {e}"))?;
            }
            Ok(())
        }
        "api-keys.json" => {
            let rows = serde_json::from_str::<Vec<crate::server::security::ApiKeyEntry>>(text)
                .map_err(|e| format!("invalid api keys document: {e}"))?;
            let mut seen = std::collections::HashSet::new();
            for row in &rows {
                if row.id.trim().is_empty() || row.key.trim().is_empty() {
                    return Err("invalid api keys document: empty id or key".into());
                }
                if !seen.insert(row.id.as_str()) {
                    return Err(format!("invalid api keys document: duplicate id '{}'", row.id));
                }
            }
            Ok(())
        }
        "dashboard-auth.json" => {
            let rec = serde_json::from_str::<crate::server::security::DashboardAuth>(text)
                .map_err(|e| format!("invalid dashboard auth document: {e}"))?;
            rec.validate()
                .map_err(|e| format!("invalid dashboard auth document: {e}"))
        }
        "proxies.json" => crate::server::proxies_admin::validate_store_document(text)
            .map_err(|e| format!("invalid proxies document: {e}")),
        // Owner validators, not parse-only: a document the owner
        // would reject or salvage-drop at load (bad pool, anchor,
        // unit rate; bogus redaction mode/storage/ttl) must fail
        // inspect/dry-run here, not restore and then degrade.
        "quota-limits.json" => {
            let doc = serde_json::from_str::<crate::router::quota::QuotaLimits>(text)
                .map_err(|e| format!("invalid quota limits document: {e}"))?;
            doc.validate()
                .map_err(|e| format!("invalid quota limits document: {e}"))
        }
        "secret-redaction.json" => crate::server::secret_redaction::validate_config_document(text)
            .map_err(|e| format!("invalid secret-redaction document: {e}")),
        "custom-system-prompt.txt" => Ok(()),
        "model-capability-overrides.json" => {
            let rows: Vec<crate::server::capability_overrides::CapabilityOverride> =
                serde_json::from_str(text)
                    .map_err(|e| format!("invalid model capability overrides document: {e}"))?;
            for row in &rows {
                row.validate()
                    .map_err(|e| format!("invalid model capability overrides document: {e}"))?;
            }
            Ok(())
        }
        "provider-prefixes.json" => {
            let map: std::collections::BTreeMap<String, String> = serde_json::from_str(text)
                .map_err(|e| format!("invalid provider prefixes document: {e}"))?;
            let mut claimed: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for (provider, prefix) in &map {
                crate::server::provider_prefixes::validate_provider_shape(provider)
                    .map_err(|e| format!("invalid provider prefixes document: {e}"))?;
                crate::server::provider_prefixes::validate_prefix_shape(prefix)
                    .map_err(|e| format!("invalid provider prefixes document: {e}"))?;
                if crate::server::provider_prefixes::is_reserved(prefix) {
                    return Err(format!(
                        "invalid provider prefixes document: prefix '{prefix}' is reserved"
                    ));
                }
                if !claimed.insert(prefix.as_str()) {
                    return Err(format!(
                        "invalid provider prefixes document: prefix '{prefix}' is claimed twice"
                    ));
                }
            }
            Ok(())
        }
        "model-aliases.json" => {
            let doc: std::collections::BTreeMap<String, String> = serde_json::from_str(text)
                .map_err(|e| format!("invalid model aliases document: {e}"))?;
            for (alias, target) in &doc {
                crate::server::model_aliases::validate_alias(alias, target)
                    .map_err(|e| format!("invalid model aliases document: {e}"))?;
            }
            Ok(())
        }
        "free-catalog-local.json" => {
            let doc: crate::free_catalog::CatalogFile = serde_json::from_str(text)
                .map_err(|e| format!("invalid free catalog local document: {e}"))?;
            if doc.schema_version != 1 {
                return Err(format!(
                    "invalid free catalog local document: unsupported schemaVersion {} (expected 1)",
                    doc.schema_version
                ));
            }
            Ok(())
        }
        "free-catalog-onboarding.json" => {
            let doc: serde_json::Value = serde_json::from_str(text)
                .map_err(|e| format!("invalid onboarding provenance document: {e}"))?;
            if doc.get("schemaVersion").and_then(|v| v.as_u64()) != Some(1) {
                return Err(
                    "invalid onboarding provenance document: unsupported schemaVersion (expected 1)"
                        .to_string(),
                );
            }
            let connections = doc
                .get("connections")
                .and_then(|v| v.as_object())
                .ok_or_else(|| {
                    "invalid onboarding provenance document: connections must be an object"
                        .to_string()
                })?;
            for (id, entry) in connections {
                let valid = ["catalogProvider", "connectionProvider"].iter().all(|field| {
                    entry
                        .get(field)
                        .and_then(|v| v.as_str())
                        .is_some_and(|v| !v.trim().is_empty())
                });
                if !valid {
                    return Err(format!(
                        "invalid onboarding provenance document: entry '{id}' needs catalogProvider and connectionProvider"
                    ));
                }
            }
            Ok(())
        }
        "api-keys.ever-configured" => {
            if text.trim() == "1" || text.trim().is_empty() {
                Ok(())
            } else {
                Err("invalid ever-configured marker document".to_string())
            }
        }
        "discovered-providers.json" => {
            let rows = serde_json::from_str::<Vec<crate::discovery::Candidate>>(text)
                .map_err(|e| format!("invalid discovered-providers document: {e}"))?;
            let mut ids = std::collections::HashSet::new();
            for row in &rows {
                if row.id.trim().is_empty() || !ids.insert(row.id.as_str()) {
                    return Err(format!(
                        "invalid discovered-providers document: empty or duplicate id '{}'",
                        row.id
                    ));
                }
                if row.enabled {
                    return Err(format!(
                        "invalid discovered-providers document: candidate '{}' is enabled; candidates are never routable",
                        row.id
                    ));
                }
            }
            Ok(())
        }
        "model-aggregates.json" => crate::state::validate_aggregates_document(text)
            .map_err(|e| format!("invalid model-aggregates document: {e}")),
        "free-catalog-overlay.json" => {
            let doc: crate::free_catalog::CatalogFile = serde_json::from_str(text)
                .map_err(|e| format!("invalid free catalog overlay document: {e}"))?;
            if doc.schema_version != 1 {
                return Err(format!(
                    "invalid free catalog overlay document: unsupported schemaVersion {} (expected 1)",
                    doc.schema_version
                ));
            }
            Ok(())
        }
        // Semantic validation for the newer tracked documents: each
        // is parsed with the exact type its owner loads, so a
        // wrong-shape-but-valid-JSON document is refused at
        // inspect/dry-run instead of quarantined at next boot.
        "provider-credentials.json" => {
            let doc: serde_json::Value = serde_json::from_str(text)
                .map_err(|e| format!("invalid provider-credentials document: {e}"))?;
            let obj = doc
                .get("providers")
                .and_then(|v| v.as_object())
                .or_else(|| doc.as_object())
                .ok_or_else(|| {
                    "invalid provider-credentials document: expected an object".to_string()
                })?;
            for (id, entry) in obj {
                serde_json::from_value::<crate::config::ProviderCredentials>(entry.clone())
                    .map_err(|e| {
                        format!("invalid provider-credentials document: entry '{id}': {e}")
                    })?;
            }
            Ok(())
        }
        "learned-rate-limits.json" => crate::router::ratelimit::validate_persisted_document(text)
            .map_err(|e| format!("invalid learned-rate-limits document: {e}")),
        "quota-usage.json" => crate::router::quota::validate_persisted_document(text)
            .map_err(|e| format!("invalid quota-usage document: {e}")),
        "selection-affinity.json" => crate::router::selection::validate_persisted_document(text)
            .map_err(|e| format!("invalid selection-affinity document: {e}")),
        "opencode-free.json" => crate::opencode_free::validate_cache_document(text)
            .map_err(|e| format!("invalid opencode-free document: {e}")),
        "opencode-free-budget.json" =>
            crate::opencode_free_budget::validate_budget_document(text)
                .map_err(|e| format!("invalid opencode-free-budget document: {e}")),
        "opencode-free-sessions.json" =>
            crate::opencode_free::validate_session_document(text)
                .map_err(|e| format!("invalid opencode-free-sessions document: {e}")),
        "aa-quality-budget.json" =>
            serde_json::from_str::<crate::aa_quality::Budget>(text)
                .map(|_| ())
                .map_err(|e| format!("invalid aa-quality-budget document: {e}")),
        "free-catalog-sync.json" => {
            serde_json::from_str::<crate::free_catalog_sync::SyncState>(text)
                .map(|_| ())
                .map_err(|e| format!("invalid free-catalog-sync document: {e}"))
        }
        "free-catalog-sync-pending.json" => {
            let pending =
                serde_json::from_str::<crate::free_catalog_sync::PendingPreview>(text)
                    .map_err(|e| format!("invalid free-catalog-sync-pending document: {e}"))?;
            if pending.overlay.schema_version != 1 {
                return Err(format!(
                    "invalid free-catalog-sync-pending document: overlay schemaVersion {} (expected 1)",
                    pending.overlay.schema_version
                ));
            }
            Ok(())
        }
        "upstream-quota-anchors.json" =>
            serde_json::from_str::<
                std::collections::BTreeMap<String, crate::upstream_quota::Anchor>,
            >(text)
            .map(|_| ())
            .map_err(|e| format!("invalid upstream-quota-anchors document: {e}")),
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
    // Name both axes: full-vs-redacted (secrets inside) and
    // filtered-vs-complete (a filtered file is not a full-state
    // recovery point, and its name must not imply one).
    let full = if backup.effectively_redacted() {
        ""
    } else {
        "-full"
    };
    let filtered = if backup.complete { "" } else { "-filtered" };
    format!("omniroute-backup-{stamp}{full}{filtered}.json")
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
    crate::time::civil_from_days(days)
}

/// The backup summary the dashboard shows before a restore: what the file
/// carries, without dumping every document.
#[derive(Debug, Serialize)]
pub struct BackupSummary {
    pub format_version: u32,
    pub mode: String,
    /// Declared mode, named as declared: `mode` in an uploaded
    /// file is attacker-controlled text, `effectively_redacted`
    /// is the verdict every gate uses.
    pub declared_mode: String,
    /// Redacted by declaration or masked content; `mode` alone is
    /// declared text and can lie in an uploaded file.
    pub effectively_redacted: bool,
    pub created_at_ms: u128,
    pub app_version: String,
    /// One row per document: name, present, and byte size.
    pub documents: Vec<DocumentSummary>,
    /// Total bytes across all present documents plus the history
    /// snapshot, when carried.
    pub total_bytes: usize,
    /// Decoded `history.db` snapshot size, when the backup carries one.
    pub history_db_bytes: Option<usize>,
    pub history_rows: Option<u64>,
    pub audit_rows: Option<u64>,
    /// Unfiltered export (every tracked document was considered;
    /// absent ones delete on restore). This is about document
    /// coverage only — a redacted backup can be `complete` while
    /// still omitting history/audit and masking every credential,
    /// which `omissions` spells out so "complete" is never read as
    /// "full fidelity".
    pub complete: bool,
    /// A `history.db` snapshot (request history + audit) rides along.
    pub history_included: bool,
    /// What this backup does not carry, in plain words.
    pub omissions: Vec<String>,
    /// Every secret-flagged tracked document (the backend's list,
    /// so the dashboard never hardcodes a stale subset) and the
    /// credential subset a redacted restore preserves whole.
    pub secret_documents: Vec<String>,
    pub credential_documents: Vec<String>,
}

/// One row of [`BackupSummary`].
#[derive(Debug, Serialize)]
pub struct DocumentSummary {
    pub name: String,
    pub present: bool,
    /// `missing` | `absent` | `present` — `present: false` alone
    /// conflated a document this backup never carried with one
    /// recorded absent (a deletion instruction when complete).
    pub state: String,
    pub bytes: usize,
    /// Secret-flagged tracked document / credential document
    /// preserved whole by a redacted restore.
    pub secret: bool,
    pub credential: bool,
}

impl Backup {
    /// A redacted rendering of this backup (for snapshot download with
    /// ?redacted=1): secret documents masked, history dropped.
    pub fn redacted_copy(&self) -> Result<Backup, String> {
        // Provenance is preserved exactly, never invented or
        // laundered: a missing document stays missing (the old
        // copy synthesised `present: false` for every tracked
        // document, turning a filtered/legacy snapshot into a
        // complete-looking set of deletion instructions), an
        // absent document stays absent, and inconsistent entries
        // (`present: false` with content, `present: true` without)
        // are refused instead of being flipped to whichever state
        // their content suggested.
        self.check_provenance()?;
        // Seed session ids from this snapshot's own memo, not only
        // live memory: a non-`ses_` warm id from another host,
        // embedded in another document of the same snapshot, is
        // unknown to this process.
        // Memo state decides seeding, fail-closed: present seeds
        // from the snapshot's own memo, absent records that no
        // memo existed (nothing to seed), and missing means this
        // backup never carried the memo — its session ids are
        // unknown here, so an embedded non-`ses_` id in another
        // document could ride out unmasked. Refuse instead of
        // seeding empty (the full copy stays downloadable).
        let seeded = match self.document_state(SESSION_DOCUMENT) {
            DocumentState::Present => extract_session_ids(
                self.file(SESSION_DOCUMENT)
                    .and_then(|entry| entry.json.as_deref())
                    .unwrap_or_default(),
            )
            .map_err(|e| {
                format!("refusing redacted copy: cannot seed session ids: {e}")
            })?,
            DocumentState::Absent => Vec::new(),
            DocumentState::Missing => {
                return Err(format!(
                    "refusing redacted copy: this backup does not carry \
                     {SESSION_DOCUMENT}, so session ids embedded in other \
                     documents cannot be seeded for masking; download the \
                     full snapshot or a redacted export instead"
                ));
            }
        };
        let _known_sessions = KnownSessionIdsGuard::install_with(seeded);
        // Known-value backstop, seeded from this snapshot's own
        // present secret documents: a plain-shaped key copied
        // bare into another document masks exact. A secret
        // document this backup never carried cannot seed (unlike
        // the session memo, whose absence refuses above, missing
        // credential documents are routine in filtered
        // snapshots); the shape/assignment passes still run.
        // A present-but-unparseable secret document refuses:
        // its values are unknown and it cannot redact safely.
        let mut known_values = Vec::new();
        for entry in &self.files {
            let tracked = TRACKED.iter().find(|t| t.name == entry.name);
            if let Some(tracked) = tracked.filter(|t| t.secret && !t.text) {
                if matches!(self.document_state(&entry.name), DocumentState::Present)
                {
                    known_values.extend(
                        collect_known_credential_values(
                            tracked.name,
                            entry.json.as_deref().unwrap_or_default(),
                        )
                        .map_err(|e| {
                            format!(
                                "refusing redacted copy: cannot seed known \
                                 credential values: {e}"
                            )
                        })?,
                    );
                }
            }
        }
        let _known_credentials =
            KnownCredentialValuesGuard::install(known_values);
        let mut files = Vec::with_capacity(self.files.len());
        for entry in &self.files {
            let tracked = TRACKED
                .iter()
                .find(|t| t.name == entry.name)
                .expect("reject_unknown_entries checked tracked names");
            let file = match self.document_state(&entry.name) {
                DocumentState::Missing => {
                    unreachable!("entry exists, so it is not missing")
                }
                DocumentState::Absent => BackupFile {
                    name: entry.name.clone(),
                    json: None,
                    present: false,
                },
                DocumentState::Present => {
                    let text = entry.json.as_deref().unwrap_or_default();
                    let json = if tracked.secret {
                        redact_document(tracked.name, text)?
                    } else if !tracked.text {
                        let mut value: serde_json::Value =
                            serde_json::from_str(text).map_err(|e|
                                format!(
                                    "{} is not valid JSON ({e})",
                                    tracked.name
                                ))?;
                        redact_credential_shaped(&mut value);
                        finish_redaction(&value)?
                    } else {
                        // Non-secret text document: known
                        // credential values still mask exact.
                        mask_known_credential_values(text)
                    };
                    BackupFile {
                        name: entry.name.clone(),
                        json: Some(json),
                        present: true,
                    }
                }
            };
            files.push(file);
        }
        Ok(Backup {
            format_version: self.format_version,
            mode: "redacted".to_string(),
            created_at_ms: self.created_at_ms,
            app_version: self.app_version.clone(),
            files,
            history_db: None,
            complete: self.complete,
            envelope_warnings: self.envelope_warnings.clone(),
        })
    }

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
                    state: match self.document_state(tracked.name) {
                        DocumentState::Missing => "missing",
                        DocumentState::Absent => "absent",
                        DocumentState::Present => "present",
                    }
                    .to_string(),
                    bytes: entry
                        .and_then(|e| e.json.as_deref())
                        .map(|s| s.len())
                        .unwrap_or(0),
                    secret: tracked.secret,
                    credential: CREDENTIAL_DOCUMENTS.contains(&tracked.name),
                }
            })
            .collect();
        BackupSummary {
            format_version: self.format_version,
            mode: self.mode.clone(),
            declared_mode: self.mode.clone(),
            effectively_redacted: self.effectively_redacted(),
            created_at_ms: self.created_at_ms,
            app_version: self.app_version.clone(),
            total_bytes: documents.iter().map(|d| d.bytes).sum::<usize>()
                + self.history_db.as_ref().map(|h| h.bytes).unwrap_or(0),
            history_db_bytes: self.history_db.as_ref().map(|h| h.bytes),
            history_rows: self.history_db.as_ref().map(|h| h.history_rows),
            audit_rows: self.history_db.as_ref().map(|h| h.audit_rows),
            complete: self.complete,
            history_included: self.history_db.is_some(),
            omissions: self.omissions(),
            secret_documents: secret_document_names(),
            credential_documents: CREDENTIAL_DOCUMENTS
                .iter()
                .map(|n| n.to_string())
                .collect(),
            documents,
        }
    }
}

/// Upload cap: JSON documents are kilobytes, but a full backup carries a
/// base64 history.db snapshot (hundreds of MB at the retention window).
/// Restore/inspect are operator-session-only, and every read of an
/// uploaded or stored backup is bounded by this cap, so peak memory
/// stays a small multiple of it. Streaming parse is the later step.
pub const MAX_UPLOAD_BYTES: usize = 512 * 1024 * 1024;

/// Parse an uploaded backup document, rejecting anything that is not one
/// before the handler reaches the filesystem.
pub fn parse_upload(bytes: &[u8]) -> Result<Backup, String> {
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err(format!(
            "backup is {} bytes, over the {MAX_UPLOAD_BYTES}-byte limit",
            bytes.len()
        ));
    }
    let raw: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| format!("not a valid backup document: {e}"))?;
    // Envelope blindness (GAP6 G8): unknown top-level / per-file
    // fields from a newer build were dropped by serde with no
    // trace. Warn in inspect/dry-run omissions; do not refuse —
    // the documents themselves are still validated semantically.
    // Collected before the move into `Backup` so a history-carrying
    // upload is never cloned whole just to read its keys.
    const ENVELOPE_KEYS: &[&str] = &[
        "format_version", "mode", "created_at_ms", "app_version", "files",
        "history_db", "complete",
    ];
    const FILE_KEYS: &[&str] = &["name", "json", "present"];
    // Bounded while collecting, not after: a 96 MiB upload of tiny
    // unknown keys would otherwise format millions of warning
    // strings just to truncate them away, and one huge key would
    // be embedded whole in the inspect response.
    fn short_field(field: &str) -> String {
        if field.chars().count() > 64 {
            format!("{}...", field.chars().take(64).collect::<String>())
        } else {
            field.to_string()
        }
    }
    let mut envelope_warnings: Vec<String> = Vec::new();
    let mut extra_warnings = 0usize;
    if let Some(object) = raw.as_object() {
        for key in object.keys() {
            if !ENVELOPE_KEYS.contains(&key.as_str()) {
                if envelope_warnings.len() < 32 {
                    envelope_warnings.push(format!(
                        "unknown backup envelope field '{}' ignored (newer build?); it will not be restored",
                        short_field(key)
                    ));
                } else {
                    extra_warnings += 1;
                }
            }
        }
        if let Some(files) = object.get("files").and_then(|f| f.as_array()) {
            for file in files {
                if let Some(file) = file.as_object() {
                    for key in file.keys() {
                        if !FILE_KEYS.contains(&key.as_str()) {
                            if envelope_warnings.len() < 32 {
                                envelope_warnings.push(format!(
                                    "unknown field '{}' on backup document '{}' ignored",
                                    short_field(key),
                                    short_field(
                                        file.get("name").and_then(|n| n.as_str()).unwrap_or("?")
                                    )
                                ));
                            } else {
                                extra_warnings += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    if extra_warnings > 0 {
        envelope_warnings.push(format!(
            "... and {extra_warnings} more unknown envelope field(s) ignored"
        ));
    }
    let mut backup: Backup = serde_json::from_value(raw)
        .map_err(|e| format!("not a valid backup document: {e}"))?;
    backup.envelope_warnings = envelope_warnings;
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
        "password_sha256": "deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef", "salt": "cafebabecafebabe", "created_at_ms": 1
    }"#;


    #[test]
    fn redacted_restore_preserves_live_credentials() {
        let source = data_dir_with(&[
            ("provider-connections.json", CONNECTIONS_JSON),
            ("provider-connection-extras.json", EXTRAS_JSON),
            ("api-keys.json", API_KEYS_JSON),
            ("dashboard-auth.json", AUTH_JSON),
            ("custom-system-prompt.txt", "be terse"),
            ("proxies.json", r#"{"proxies":[{"id":"p1","kind":"http","url":"http://proxyuser:proxypass@proxy.internal:8080","username":"proxyuser","password":"proxypass","enabled":true}]}"#,),
        ]);
        let backup = export(source.path(), true).unwrap();
        // Live target with its own credentials: a redacted restore
        // must neither overwrite them with placeholders nor delete
        // credential documents recorded absent (complete export of a
        // source without provider-credentials.json).
        let live_keys = r#"[{"id":"live","name":"live","key":"or-livekeyvalue","enabled":true}]"#;
        let live_creds = r#"{"openai":{"api_key":"sk-live-credential"}}"#;
        let target = data_dir_with(&[
            ("api-keys.json", live_keys),
            ("provider-credentials.json", live_creds),
            ("quotas.json", "[]"),
        ]);
        let preview = preview_backup(&backup, true, false).unwrap();
        assert!(
            preview.would_delete.contains(&"quotas.json".to_string()),
            "complete present:false deletion disclosed: {preview:?}"
        );
        assert!(
            !preview.would_delete.contains(&"provider-credentials.json".to_string()),
            "credential deletion must not be planned: {preview:?}"
        );
        assert!(
            !preview.would_write.contains(&"api-keys.json".to_string()),
            "credential overwrite must not be planned: {preview:?}"
        );
        let report = restore(target.path(), &backup, true).unwrap();
        assert!(
            report.warnings.iter().any(|w| w.contains("live credentials preserved")),
            "{report:?}"
        );
        assert_eq!(
            std::fs::read_to_string(target.path().join("api-keys.json")).unwrap(),
            live_keys,
            "live keys untouched by redacted restore"
        );
        assert_eq!(
            std::fs::read_to_string(target.path().join("provider-credentials.json")).unwrap(),
            live_creds,
            "absent credential document not deleted by redacted restore"
        );
        assert!(!target.path().join("quotas.json").exists(), "non-credential absent doc deleted");
        assert!(!target.path().join("provider-connections.json").exists(), "placeholders not installed");
        assert!(!target.path().join("dashboard-auth.json").exists(), "placeholder password not installed");
        // Non-credential secret-flagged documents still restore,
        // placeholders neutralised.
        let prompt = std::fs::read_to_string(target.path().join("custom-system-prompt.txt")).unwrap();
        assert_eq!(prompt, "");
        // Omissions disclose both halves before confirmation.
        let omissions = backup.omissions().join(" ");
        assert!(omissions.contains("will be DELETED"), "{omissions}");
        assert!(omissions.contains("never deleted"), "{omissions}");
        assert!(omissions.contains("never overwritten"), "{omissions}");
    }

    #[test]
    fn redacted_export_strips_opencode_session_ids_everywhere() {
        // Eli blocker 4 canary: session ids as memo values, warm
        // array strings, warm_refusals keys, and memo seed hashes.
        let sessions = r#"{
            "memo": {"seedhashcanary": {"session": "ses_memocanary", "used_at_ms": 1}},
            "warm": {"opencode-zen": ["ses_warmcanary"]},
            "admission_blocked": true, "blocked_at_ms": 2,
            "new_session_refusals": 3,
            "warm_refusals": {"opencode-zen": {"ses_refusalcanary": 1}},
            "future_field": {"session": "ses_futurecanary"}
        }"#;
        let source = data_dir_with(&[("opencode-free-sessions.json", sessions)]);
        let redacted = export(source.path(), true).unwrap();
        let blob = redacted
            .files
            .iter()
            .filter_map(|f| f.json.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        for canary in [
            "ses_memocanary",
            "ses_warmcanary",
            "ses_refusalcanary",
            "ses_futurecanary",
            "seedhashcanary",
        ] {
            assert!(!blob.contains(canary), "{canary} leaked: {blob}");
        }
        // Complete includes the sessions document; redacted strips
        // ids but keeps the shape, and restoring it drops the
        // placeholders instead of arming them upstream.
        assert!(redacted.complete);
        validate_backup(&redacted, true).unwrap();
        // Sessions are credentials: a redacted restore preserves the
        // live memo and installs no placeholder ids.
        let live_sessions = r#"{"memo":{},"warm":{"opencode-zen":["ses_livecanary"]}}"#;
        let target = data_dir_with(&[("opencode-free-sessions.json", live_sessions)]);
        let report = restore(target.path(), &redacted, true).unwrap();
        assert!(
            report.warnings.iter().any(|w| w.contains("opencode-free-sessions.json")),
            "{report:?}"
        );
        assert_eq!(
            std::fs::read_to_string(target.path().join("opencode-free-sessions.json")).unwrap(),
            live_sessions
        );
        // Full export carries sessions verbatim (complete = everything).
        let full = export(source.path(), false).unwrap();
        assert_eq!(
            full.file("opencode-free-sessions.json").unwrap().json.as_deref(),
            Some(sessions)
        );
        // Misshapen sessions fail closed on redacted export.
        let bad = data_dir_with(&[(
            "opencode-free-sessions.json",
            r#"{"warm": {"opencode-zen": [123]}}"#,
        )]);
        assert!(export(bad.path(), true).is_err());
    }

    #[test]
    fn custom_session_memo_file_is_backed_up_and_restored() {
        let source = data_dir_with(&[(
            "warm-custom.json",
            r#"{"memo":{},"warm":{"opencode-zen":["ses_custom"]}}"#,
        )]);
        let backup =
            export_with_session_file(source.path(), false, Some("warm-custom.json")).unwrap();
        assert!(
            backup
                .file("opencode-free-sessions.json")
                .is_some_and(|f| f.present),
            "custom session file must travel under the canonical name"
        );
        let target = tempfile::tempdir().unwrap();
        restore_with_session_file(target.path(), &backup, false, Some("other-name.json"))
            .unwrap();
        assert!(target.path().join("other-name.json").exists());
        assert!(!target.path().join("opencode-free-sessions.json").exists());
        // Collision with a tracked document is refused, in any
        // spelling that resolves to it or outside the data dir.
        for bad in [
            "settings.json",
            "SETTINGS.JSON",
            "settings.json.",
            "../warm.json",
            ".omniroute.lock",
            "omniroute.pid",
            "settings.json::$DATA",
            "CON.json",
            "nul",
        ] {
            assert!(
                export_with_session_file(source.path(), false, Some(bad)).is_err(),
                "{bad} must be refused"
            );
        }
    }

    #[test]
    fn envelope_unknown_fields_warn_and_semantic_validation_refuses_wrong_shapes() {
        let upload = br#"{
            "format_version": 2, "mode": "full", "created_at_ms": 0,
            "app_version": "99.0.0", "future_envelope": true,
            "files": [{"name": "quota-usage.json", "json": "{\"zzz\":1}",
                       "present": true, "future_file_field": 1}],
            "complete": false
        }"#;
        let backup = parse_upload(upload).unwrap();
        let omissions = backup.omissions().join(" ");
        assert!(omissions.contains("future_envelope"), "{omissions}");
        assert!(omissions.contains("future_file_field"), "{omissions}");
        assert!(omissions.contains("lrc-dumps/"), "{omissions}");
        assert!(omissions.contains("history-jsonl-backup/"), "{omissions}");
        assert!(omissions.contains("created_at_ms is 0"), "{omissions}");
        // Warning collection is bounded while collecting: many
        // unknown keys (one of them huge) yield at most 32 named
        // warnings plus a summary, each of bounded length.
        let mut many = serde_json::json!({
            "format_version": 2, "mode": "full", "created_at_ms": 1,
            "app_version": "99.0.0", "files": [], "complete": false
        });
        let object = many.as_object_mut().unwrap();
        object.insert("x".repeat(10_000), serde_json::json!(true));
        for i in 0..100 {
            object.insert(format!("unknown_{i}"), serde_json::json!(true));
        }
        let capped = parse_upload(many.to_string().as_bytes()).unwrap();
        assert_eq!(capped.envelope_warnings.len(), 33, "{:?}", capped.envelope_warnings);
        assert!(capped.envelope_warnings.iter().all(|w| w.len() < 256));
        assert!(capped.envelope_warnings[32].contains("more unknown envelope"));
        // quota-usage {"zzz":1} is valid JSON, wrong shape: refused.
        assert!(validate_backup(&backup, false).is_err());
        // Duplicate combo ids + >1024 steps refused at validation.
        let dup = backup_with(vec![BackupFile {
            name: "combos.json".into(),
            json: Some(
                r#"[{"id":"c1","name":"a","providers":["p/m"]},
                    {"id":"c1","name":"b","providers":["p/m"]}]"#
                    .into(),
            ),
            present: true,
        }]);
        assert!(validate_backup(&dup, false)
            .unwrap_err()
            .contains("duplicate combo id"));
        let steps: Vec<String> = (0..1025).map(|i| format!("p{i}/m")).collect();
        let big = backup_with(vec![BackupFile {
            name: "combos.json".into(),
            json: Some(
                serde_json::json!([{"id":"c1","name":"a","providers":steps}]).to_string()
            ),
            present: true,
        }]);
        assert!(validate_backup(&big, false).unwrap_err().contains("cap"));
    }

    #[test]
    fn legacy_redacted_secret_redaction_nulls_repair_and_validate() {
        let legacy = r#"{
            "enabled": true, "mode": "vault", "storage": "ram",
            "categories": {"provider_keys": true, "generic": true,
                           "passwords": null, "pii": false},
            "counters": {"openai": 3, "password": null, "generic": null},
            "overrides": {"key_1": {"enabled": false, "mode": null}}
        }"#;
        let (repaired, warnings) =
            sanitize_placeholders("secret-redaction.json", legacy).unwrap();
        assert!(!warnings.is_empty());
        validate_document("secret-redaction.json", &repaired).unwrap();
        let value: serde_json::Value = serde_json::from_str(&repaired).unwrap();
        assert_eq!(value["categories"]["passwords"], true);
        assert_eq!(value["counters"]["openai"], 3);
        assert!(value["counters"].get("password").is_none());
        assert_eq!(value["enabled"], true);
    }

    #[test]
    fn restore_placeholder_clearing_mirrors_export_pairs_and_subtrees() {
        // Regression: export masks credential pairs and every
        // leaf under a credential-shaped key, but restore only
        // nulled a placeholder string sitting directly under a
        // credential-shaped key. Pair values (`name`/`value`
        // are not credential-shaped by themselves), duplicate
        // and compound value slots, nested pair values, and
        // array/object subtrees under credential keys therefore
        // went live as placeholders. Benign pairs/fields, which
        // export leaves alone, must stay untouched.
        let future = serde_json::json!({
            "sig_pair": {"name": "X-Signature", "value": "ab****"},
            "token_pair": {"key": "API_TOKEN", "value": "ab****"},
            "dup_pair": {"name": "api_key", "value": "ab****",
                         "val": "cd****", "content": "ef****"},
            "compound_pair": {"header_name": "X-Api-Key",
                              "header_value": "ab****"},
            "nested_pair": {"name": "api_key", "value": {
                "inner": "ab****", "list": ["cd****", "keep"],
                "label": "keep"}},
            "array_pair": {"name": "api_key", "value": ["ab****", "keep"]},
            "api_token": ["ab****", "keep", 123, true],
            "auth": {"scheme": "bearer", "inner": "ab****",
                     "nested": {"deep": "cd****"}, "count": 3},
            "benign_pair": {"name": "model", "value": "gpt-x"},
            "benign_placeholder_pair": {"name": "model", "value": "ab****"},
            "benign_compound": {"header_name": "X-Model",
                                "header_value": "ab****"},
            "label": "ab****",
            "note": "keep",
            "show_full_api_keys": true
        });
        for (name, mut doc) in [
            ("settings.json", serde_json::json!({})),
            (
                "selection-affinity.json",
                serde_json::json!({"pins": {}, "stats": {"selections": 9}}),
            ),
        ] {
            doc["future"] = future.clone();
            let (repaired, warnings) = sanitize_placeholders(name, &doc.to_string()).unwrap();
            assert!(!warnings.is_empty(), "{name}: {repaired}");
            let value: serde_json::Value = serde_json::from_str(&repaired).unwrap();
            let future = &value["future"];
            for slot in [
                &future["sig_pair"]["value"],
                &future["token_pair"]["value"],
                &future["dup_pair"]["value"],
                &future["dup_pair"]["val"],
                &future["dup_pair"]["content"],
                &future["compound_pair"]["header_value"],
                &future["nested_pair"]["value"]["inner"],
                &future["nested_pair"]["value"]["list"][0],
                &future["array_pair"]["value"][0],
                &future["api_token"][0],
                &future["auth"]["inner"],
                &future["auth"]["nested"]["deep"],
            ] {
                assert!(slot.is_null(), "{name} placeholder not cleared: {repaired}");
            }
            assert_eq!(future["sig_pair"]["name"], "X-Signature", "{name}");
            assert_eq!(future["token_pair"]["key"], "API_TOKEN", "{name}");
            assert_eq!(
                future["compound_pair"]["header_name"], "X-Api-Key",
                "{name}"
            );
            assert_eq!(future["nested_pair"]["value"]["list"][1], "keep", "{name}");
            assert_eq!(future["nested_pair"]["value"]["label"], "keep", "{name}");
            assert_eq!(future["array_pair"]["value"][1], "keep", "{name}");
            assert_eq!(future["api_token"][1], "keep", "{name}");
            assert_eq!(future["api_token"][2], 123, "{name}");
            assert_eq!(future["api_token"][3], true, "{name}");
            assert_eq!(future["auth"]["scheme"], "bearer", "{name}");
            assert_eq!(future["auth"]["count"], 3, "{name}");
            assert_eq!(future["benign_pair"]["value"], "gpt-x", "{name}");
            assert_eq!(
                future["benign_placeholder_pair"]["value"], "ab****",
                "{name} benign pair touched: {repaired}"
            );
            assert_eq!(
                future["benign_compound"]["header_value"], "ab****",
                "{name}"
            );
            assert_eq!(future["label"], "ab****", "{name}");
            assert_eq!(future["note"], "keep", "{name}");
            assert_eq!(future["show_full_api_keys"], true, "{name}");
            if name == "selection-affinity.json" {
                assert_eq!(value["stats"]["selections"], 9, "{repaired}");
            }
        }

        // Secret-redaction clears in its own arm, before the
        // null repair: known typed placeholders repair to
        // defaults/drop, unknown pair/subtree placeholders
        // null, and the owner validator accepts the result.
        let legacy = r#"{
            "enabled": true, "mode": "vault", "storage": "ram",
            "categories": {"provider_keys": true, "generic": true,
                           "passwords": "pa****", "pii": false},
            "counters": {"openai": 3, "password": "pa****"},
            "overrides": {"key_1": {"enabled": false, "mode": "vault",
                                    "name": "api_key", "value": "ab****"}},
            "future_pair": {"name": "X-Signature", "value": "ab****"},
            "api_token": ["ab****", "keep"]
        }"#;
        let (repaired, warnings) = sanitize_placeholders("secret-redaction.json", legacy).unwrap();
        assert!(!warnings.is_empty());
        validate_document("secret-redaction.json", &repaired).unwrap();
        let value: serde_json::Value = serde_json::from_str(&repaired).unwrap();
        assert_eq!(value["categories"]["passwords"], true, "{repaired}");
        assert_eq!(value["counters"]["openai"], 3, "{repaired}");
        assert!(value["counters"].get("password").is_none(), "{repaired}");
        assert_eq!(value["overrides"]["key_1"]["mode"], "vault", "{repaired}");
        assert!(value["overrides"]["key_1"]["value"].is_null(), "{repaired}");
        assert!(value["future_pair"]["value"].is_null(), "{repaired}");
        assert!(value["api_token"][0].is_null(), "{repaired}");
        assert_eq!(value["api_token"][1], "keep", "{repaired}");
        assert_eq!(value["mode"], "vault", "{repaired}");
    }

    #[test]
    fn redacted_selection_affinity_round_trips_and_legacy_masks_repair() {
        // Regression: the generic credential walk masked the
        // `_tokens` counters (and pin account_key) as numeric /
        // string credentials, restore nulled the placeholders,
        // and the u64 validator refused every redacted backup
        // carrying this document, even with allow_redacted.
        let affinity = r#"{
            "pins": {"openai\u001fgpt-x\u001fhashcanary": {
                "provider": "openai", "model": "gpt-x",
                "account_key": "acct-canary-123", "group": "org-canary",
                "est_prefix_tokens": 123456, "created_ms": 1,
                "last_seen_ms": 2, "hits": 3}},
            "stats": {"selections": 9, "affinity_hits": 4,
                "affinity_group_hits": 1, "new_conversations": 2,
                "affinity_broken": 1, "spreads": 1,
                "cold_ingest_tokens": 987654,
                "est_cache_saved_tokens": 555555,
                "reason_counts": {"affinity-hit": 4}}
        }"#;
        let source = data_dir_with(&[("selection-affinity.json", affinity)]);
        let redacted = export(source.path(), true).unwrap();
        let doc = redacted
            .file("selection-affinity.json")
            .unwrap()
            .json
            .clone()
            .unwrap();
        for canary in ["hashcanary", "acct-canary-123", "org-canary"] {
            assert!(!doc.contains(canary), "{canary} leaked: {doc}");
        }
        let value: serde_json::Value = serde_json::from_str(&doc).unwrap();
        assert_eq!(value["stats"]["cold_ingest_tokens"], 987654);
        assert_eq!(value["stats"]["est_cache_saved_tokens"], 555555);
        validate_backup(&redacted, true).unwrap();
        let target = tempfile::tempdir().unwrap();
        restore(target.path(), &redacted, true).unwrap();
        let installed =
            std::fs::read_to_string(target.path().join("selection-affinity.json")).unwrap();
        validate_document("selection-affinity.json", &installed).unwrap();
        let installed: serde_json::Value = serde_json::from_str(&installed).unwrap();
        assert_eq!(installed["stats"]["cold_ingest_tokens"], 987654);
        assert!(
            installed["pins"].as_object().unwrap().is_empty(),
            "placeholder-keyed pins are dropped, not installed: {installed}"
        );

        // Legacy redacted shape (counters/account masked by the
        // generic walk) repairs to inert defaults and validates.
        let legacy = r#"{
            "pins": {"openai\u001fgpt-x\u001fhash": {
                "provider": "openai", "model": "gpt-x",
                "account_key": "ac****", "group": "org",
                "est_prefix_tokens": "****", "created_ms": 1,
                "last_seen_ms": 2, "hits": 3}},
            "stats": {"selections": 9, "affinity_hits": 4,
                "affinity_group_hits": 1, "new_conversations": 2,
                "affinity_broken": 1, "spreads": 1,
                "cold_ingest_tokens": "****",
                "est_cache_saved_tokens": null,
                "reason_counts": {"affinity-hit": 4}}
        }"#;
        let (repaired, warnings) =
            sanitize_placeholders("selection-affinity.json", legacy).unwrap();
        assert!(!warnings.is_empty());
        validate_document("selection-affinity.json", &repaired).unwrap();
        let value: serde_json::Value = serde_json::from_str(&repaired).unwrap();
        assert_eq!(value["stats"]["cold_ingest_tokens"], 0);
        assert_eq!(value["stats"]["est_cache_saved_tokens"], 0);
        assert_eq!(value["stats"]["selections"], 9);

        // Misshapen known fields fail closed on redacted export.
        let bad = data_dir_with(&[(
            "selection-affinity.json",
            r#"{"pins":{},"stats":{"cold_ingest_tokens":"many"}}"#,
        )]);
        assert!(export(bad.path(), true).is_err());
    }

    #[test]
    fn redacted_selection_affinity_masks_misshapen_pin_and_secret_shaped_keys() {
        // Regression: provider/model were exempt from the generic
        // walk with no shape check, reason_counts keys stayed
        // verbatim, and secret-shaped unknown field names were
        // never renamed, so a misshapen document leaked secrets
        // through a redacted export.
        let affinity = r#"{
            "sk-topcanary123456": {"note": "x"},
            "pins": {"openai\u001fgpt-x\u001fhashcanary": {
                "provider": "openai", "model": "sk-modelcanary123456",
                "account_key": "acct-canary-123", "group": "org-canary",
                "sk-pincanary123456": 1,
                "est_prefix_tokens": 10, "created_ms": 1,
                "last_seen_ms": 2, "hits": 3}},
            "stats": {"selections": 9, "sk-statscanary123456": 1,
                "reason_counts": {"affinity-hit": 4,
                    "sk-reasoncanary123456": 2,
                    "ses_reasoncanary123456": 1}}
        }"#;
        let source = data_dir_with(&[("selection-affinity.json", affinity)]);
        let redacted = export(source.path(), true).unwrap();
        let doc = redacted
            .file("selection-affinity.json")
            .unwrap()
            .json
            .clone()
            .unwrap();
        for canary in [
            "topcanary",
            "modelcanary",
            "pincanary",
            "statscanary",
            "reasoncanary",
            "hashcanary",
            "acct-canary-123",
            "org-canary",
        ] {
            assert!(!doc.contains(canary), "{canary} leaked: {doc}");
        }
        let value: serde_json::Value = serde_json::from_str(&doc).unwrap();
        let pin = value["pins"].as_object().unwrap().values().next().unwrap();
        assert_eq!(pin["provider"], "openai", "normal provider id unchanged: {doc}");
        assert_eq!(
            value["stats"]["reason_counts"]["affinity-hit"], 4,
            "normal reason name unchanged: {doc}"
        );

        // A non-string provider (object smuggling a credential)
        // fails closed instead of riding out verbatim.
        let bad = data_dir_with(&[(
            "selection-affinity.json",
            r#"{"pins":{"k":{"provider":{"api_key":"sk-providercanary123456"},
                "model":"gpt-x"}},"stats":{}}"#,
        )]);
        assert!(export(bad.path(), true).is_err());
    }

    #[test]
    fn redacted_selection_affinity_masks_credential_named_unknown_scalars() {
        // Regression: the unknown-field loops (top level, pin,
        // stats) walked values without their field names, so a
        // credential-named numeric or plain string with no known
        // secret shape leaked verbatim in a redacted export.
        for (label, secret, canary) in [
            ("numeric", serde_json::json!(123456789), "123456789"),
            ("short string", serde_json::json!("abc12"), "abc12"),
            (
                "plain long string",
                serde_json::json!("plainlongcanaryvalue123"),
                "plainlongcanaryvalue123",
            ),
        ] {
            let affinity = serde_json::json!({
                "api_key": secret.clone(),
                "pins": {"pin-key": {
                    "provider": "openai", "model": "gpt-x",
                    "api_key": secret.clone(), "hits": 3}},
                "stats": {"selections": 9, "api_key": secret.clone(),
                    "reason_counts": {"affinity-hit": 4}}
            })
            .to_string();
            let source = data_dir_with(&[("selection-affinity.json", &affinity)]);
            let redacted = export(source.path(), true).unwrap();
            let doc = redacted
                .file("selection-affinity.json")
                .unwrap()
                .json
                .clone()
                .unwrap();
            assert!(!doc.contains(canary), "{label} api_key leaked: {doc}");
            let value: serde_json::Value = serde_json::from_str(&doc).unwrap();
            let pin = value["pins"].as_object().unwrap().values().next().unwrap();
            for (level, slot) in [
                ("top", &value["api_key"]),
                ("pin", &pin["api_key"]),
                ("stats", &value["stats"]["api_key"]),
            ] {
                assert_ne!(slot, &secret, "{label} {level} api_key unmasked: {doc}");
            }
            assert_eq!(pin["provider"], "openai", "{label}: {doc}");
            assert_eq!(pin["model"], "gpt-x", "{label}: {doc}");
            assert_eq!(pin["hits"], 3, "{label}: {doc}");
            assert_eq!(value["stats"]["selections"], 9, "{label}: {doc}");
            assert_eq!(
                value["stats"]["reason_counts"]["affinity-hit"], 4,
                "{label}: {doc}"
            );
        }
    }

    #[test]
    fn redacted_selection_affinity_masks_credential_pairs() {
        // Regression: the unknown-field loops (top level, pin,
        // stats) walked each field alone, so a `{name, value}`
        // credential pair sitting directly on one of those
        // objects leaked verbatim: neither field is
        // credential-shaped by itself. The generic walk masks
        // the pair at object level; the dedicated redactor now
        // does the same before its unknown-field loops.
        for (label, secret, canary) in [
            (
                "string",
                serde_json::json!("paircanaryvalue123"),
                "paircanaryvalue123",
            ),
            ("numeric", serde_json::json!(123456789), "123456789"),
        ] {
            let affinity = serde_json::json!({
                "name": "api_key", "value": secret.clone(),
                "val": secret.clone(),
                "pins": {"pin-key": {
                    "provider": "openai", "model": "gpt-x",
                    "name": "api_key", "value": secret.clone(),
                    "hits": 3}},
                "stats": {"selections": 9,
                    "name": "api_key", "value": secret.clone(),
                    "reason_counts": {"affinity-hit": 4}}
            })
            .to_string();
            let source = data_dir_with(&[("selection-affinity.json", &affinity)]);
            let redacted = export(source.path(), true).unwrap();
            let doc = redacted
                .file("selection-affinity.json")
                .unwrap()
                .json
                .clone()
                .unwrap();
            assert!(!doc.contains(canary), "{label} pair value leaked: {doc}");
            let value: serde_json::Value = serde_json::from_str(&doc).unwrap();
            let pin = value["pins"].as_object().unwrap().values().next().unwrap();
            for (level, slot) in [
                ("top", &value["value"]),
                ("top duplicate", &value["val"]),
                ("pin", &pin["value"]),
                ("stats", &value["stats"]["value"]),
            ] {
                assert_ne!(slot, &secret, "{label} {level} pair value unmasked: {doc}");
            }
            assert_eq!(pin["provider"], "openai", "{label}: {doc}");
            assert_eq!(pin["model"], "gpt-x", "{label}: {doc}");
            assert_eq!(pin["hits"], 3, "{label}: {doc}");
            assert_eq!(value["stats"]["selections"], 9, "{label}: {doc}");
            assert_eq!(
                value["stats"]["reason_counts"]["affinity-hit"], 4,
                "{label}: {doc}"
            );
        }

        // A pair whose name is not credential-shaped is ordinary
        // data and stays verbatim at every level.
        let affinity = serde_json::json!({
            "name": "model", "value": "gpt-x",
            "pins": {"pin-key": {
                "provider": "openai", "model": "gpt-x",
                "name": "model", "value": "gpt-x", "hits": 3}},
            "stats": {"selections": 9,
                "name": "model", "value": "gpt-x",
                "reason_counts": {"affinity-hit": 4}}
        })
        .to_string();
        let source = data_dir_with(&[("selection-affinity.json", &affinity)]);
        let redacted = export(source.path(), true).unwrap();
        let doc = redacted
            .file("selection-affinity.json")
            .unwrap()
            .json
            .clone()
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(&doc).unwrap();
        let pin = value["pins"].as_object().unwrap().values().next().unwrap();
        for (level, slot) in [
            ("top", &value["value"]),
            ("pin", &pin["value"]),
            ("stats", &value["stats"]["value"]),
        ] {
            assert_eq!(slot, "gpt-x", "benign {level} pair value changed: {doc}");
        }
        assert_eq!(pin["provider"], "openai", "{doc}");
        assert_eq!(pin["hits"], 3, "{doc}");
        assert_eq!(value["stats"]["selections"], 9, "{doc}");
        assert_eq!(value["stats"]["reason_counts"]["affinity-hit"], 4, "{doc}");
    }

    #[test]
    fn complete_backup_absent_document_deletes_filtered_does_not() {
        let source = data_dir_with(&[("combos.json", "[]")]);
        let complete = export(source.path(), false).unwrap();
        assert!(complete.complete);
        let target = data_dir_with(&[("quotas.json", "[]"), ("combos.json", "[]")]);
        let report = restore(target.path(), &complete, false).unwrap();
        assert!(report.deleted_absent.contains(&"quotas.json".to_string()));
        assert!(!target.path().join("quotas.json").exists());

        let filtered = export_filtered(source.path(), false, Some(&["combos.json".to_string()])).unwrap();
        assert!(!filtered.complete);
        let target2 = data_dir_with(&[("quotas.json", "[]")]);
        restore(target2.path(), &filtered, false).unwrap();
        assert!(target2.path().join("quotas.json").exists());
    }


    #[test]
    fn complete_backup_covers_usage_state_and_names_never_export() {
        let source = data_dir_with(&[
            ("quota-usage.json", r#"{"saved_at_ms":1,"accounts":{}}"#),
            ("upstream-quota-anchors.json", "{}"),
            ("provider-credentials.json", r#"{"openai":{"api_key":"sk-canary-credential"}}"#,),
            ("api-keys.ever-configured", "1\n"),
            ("dashboard-sessions.json", r#"{"record":"x","sessions":{"tok":1}}"#,),
            ("secret-redaction-vault.json", "{}"),
            ("model-catalog.json", "{}"),
        ]);
        let full = export(source.path(), false).unwrap();
        assert_eq!(full.format_version, 2);
        assert!(full.app_version.contains('+'), "{}", full.app_version);
        for name in [
            "quota-usage.json",
            "upstream-quota-anchors.json",
            "provider-credentials.json",
            "api-keys.ever-configured",
        ] {
            assert!(full.file(name).is_some_and(|f| f.present), "{name}");
        }
        for name in [
            "dashboard-sessions.json",
            "secret-redaction-vault.json",
            "model-catalog.json",
        ] {
            assert!(full.file(name).is_none(), "{name} must not be carried");
        }
        let omissions = full.omissions().join(" ");
        assert!(omissions.contains("dashboard-sessions.json"), "{omissions}");
        assert!(omissions.contains("model-catalog.json"), "{omissions}");
        let redacted = export(source.path(), true).unwrap();
        let creds = redacted
            .file("provider-credentials.json")
            .unwrap()
            .json
            .clone()
            .unwrap();
        assert!(!creds.contains("sk-canary-credential"), "{creds}");
        let target = data_dir_with(&[
            ("quota-usage.json", r#"{"saved_at_ms":2,"accounts":{"stale":{}}}"#,),
            ("dashboard-sessions.json", "keep-me"),
        ]);
        let empty_source = tempfile::tempdir().unwrap();
        let complete_empty = export(empty_source.path(), false).unwrap();
        restore(target.path(), &complete_empty, false).unwrap();
        assert!(!target.path().join("quota-usage.json").exists());
        assert_eq!(
            std::fs::read_to_string(target.path().join("dashboard-sessions.json")).unwrap(),
            "keep-me"
        );
    }

    #[test]
    fn legacy_v1_complete_backup_names_missing_documents_and_leaves_them() {
        let mut legacy = export(tempfile::tempdir().unwrap().path(), false).unwrap();
        legacy.format_version = 1;
        legacy
            .files
            .retain(|f| f.name != "quota-usage.json");
        assert!(legacy
            .omissions()
            .iter()
            .any(|o| o.contains("quota-usage.json")));
        let target = data_dir_with(&[("quota-usage.json", "{}")]);
        restore(target.path(), &legacy, false).unwrap();
        assert!(target.path().join("quota-usage.json").exists());
    }

    #[test]
    fn export_inspect_restore_round_trip_both_modes() {
        // The regression: redaction nulled the boolean
        // `security.show_full_api_keys` (its name contains "apikey"),
        // so inspect/restore 400ed even with allow_redacted.
        let settings = r#"{
            "security": {"cors_allowed_origins": [], "show_full_api_keys": true},
            "proxy_defaults": {"default_strategy": "priority",
                "sticky_session_window_seconds": 0,
                "egress_proxy_url": "http://user:egresspass@proxy.internal:8080"}
        }"#;
        let source = data_dir_with(&[
            ("settings.json", settings),
            ("provider-connections.json", CONNECTIONS_JSON),
            ("api-keys.json", API_KEYS_JSON),
            ("dashboard-auth.json", AUTH_JSON),
            ("combos.json", "[]"),
        ]);

        // Full: validates without the flag, summary says what it is.
        let full = export(source.path(), false).unwrap();
        assert!(full.complete);
        validate_backup(&full, false).unwrap();
        let summary = full.summary();
        assert!(summary.complete);
        assert!(
            summary.omissions.iter().all(|o| !o.contains("masked")),
            "{:?}",
            summary.omissions
        );
        let target = tempfile::tempdir().unwrap();
        restore(target.path(), &full, false).unwrap();
        let restored: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(target.path().join("settings.json")).unwrap(),
        )
        .unwrap();
        // Import strips the security group to the local default; the
        // point is it stays a boolean the validator accepts.
        assert!(restored["security"]["show_full_api_keys"].is_boolean(), "{restored}");

        // Redacted: boolean survives as a boolean, inspect validates
        // with allow_redacted, and the summary labels the omissions
        // instead of letting complete:true imply full fidelity.
        let redacted = export(source.path(), true).unwrap();
        assert!(redacted.complete, "unfiltered export is complete");
        assert!(redacted.history_db.is_none());
        let doc: serde_json::Value = serde_json::from_str(
            redacted.file("settings.json").unwrap().json.as_deref().unwrap(),
        )
        .unwrap();
        assert_eq!(
            doc["security"]["show_full_api_keys"], true,
            "boolean must not be nulled by redaction: {doc}"
        );
        assert!(
            !doc.to_string().contains("egresspass"),
            "egress password leaked: {doc}"
        );
        validate_backup(&redacted, true).unwrap();
        assert!(validate_backup(&redacted, false).is_err());
        let summary = redacted.summary();
        assert!(summary.complete && !summary.history_included);
        assert!(
            summary.omissions.iter().any(|o| o.contains("history.db")),
            "{:?}",
            summary.omissions
        );
        assert!(
            summary.omissions.iter().any(|o| o.contains("masked")),
            "{:?}",
            summary.omissions
        );
        let target = tempfile::tempdir().unwrap();
        restore(target.path(), &redacted, true).unwrap();

        // A redacted backup produced by the old build (boolean already
        // nulled) is repaired at restore instead of 400ing forever.
        let mut legacy = redacted.clone();
        for file in &mut legacy.files {
            if file.name == "settings.json" {
                let mut doc: serde_json::Value =
                    serde_json::from_str(file.json.as_deref().unwrap()).unwrap();
                doc["security"]["show_full_api_keys"] = serde_json::Value::Null;
                file.json = Some(doc.to_string());
            }
        }
        validate_backup(&legacy, true).unwrap();
        let target = tempfile::tempdir().unwrap();
        let report = restore(target.path(), &legacy, true).unwrap();
        assert!(
            report.warnings.iter().any(|w| w.contains("show_full_api_keys")),
            "{report:?}"
        );
        let restored: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(target.path().join("settings.json")).unwrap(),
        )
        .unwrap();
        // strip_imported_cors_origins replaces security with the local
        // default on a fresh target; either way it is a boolean.
        assert!(restored["security"]["show_full_api_keys"].is_boolean(), "{restored}");
    }

    #[test]
    fn redacted_export_strips_username_query_and_unknown_secrets() {
        let source = data_dir_with(&[
            ("provider-connections.json", r#"[{"id":"c1","provider":"openai","api_key":"sk-livevalue","base_url":"https://api.example.com/v1?api_key=querycanary&x=1","enabled":true,"custom":{"username":"usercanary","webhook_secret":"hookcanary","note":"Bearer bearercanary","tokens":["tokenscanary"],"auth":{"value":"authvaluecanary"},"session_id":"sessioncanary","cookie":"cookiecanary","jwt":"jwtcanary","bearer":"bearervaluecanary","signature":"signaturecanary"}}]"#,)
        ]);
        let backup = export(source.path(), true).unwrap();
        let blob = backup.files.iter().filter_map(|f| f.json.as_deref()).collect::<Vec<_>>().join("\n");
        for canary in [
            "querycanary", "usercanary", "hookcanary", "bearercanary", "tokenscanary",
            "authvaluecanary", "sessioncanary", "cookiecanary", "jwtcanary",
            "bearervaluecanary", "signaturecanary",
        ] {
            assert!(!blob.contains(canary), "{canary} leaked: {blob}");
        }
    }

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
            blob.contains("****@proxy.internal:8080") && !blob.contains("user:"),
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
        assert!(blob.contains("****@proxy.internal:8080") && !blob.contains("user:"));
        assert!(blob.contains("\"expires_at\": 123"));
        // `oauth` is credential-shaped (BLOCK5): every string leaf
        // masks in a redacted export, `project_id` included; the
        // restore placeholder pass nulls it and disables the row.
        assert!(!blob.contains("\"project_id\": \"proj\""));
        // Full export remains verbatim.
        let full = export(dir.path(), false).unwrap();
        assert_eq!(full.file("settings.json").unwrap().json.as_deref(), Some(settings));
    }

    #[test]
    fn redacted_export_fails_closed_on_corrupt_or_misshapen_secret_documents() {
        for (name, text) in [
            ("provider-connections.json", "[{\"api_key\":\"canary-truncated\"",),
            ("provider-connections.json", "{\"api_key\":\"canary-shape\"}",),
            ("provider-connections.json", "[{\"api_key\":123}]"),
            ("provider-connections.json", "[{\"oauth\":\"canary-oauth\"}]",),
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

    /// The CI restore drill (docs/backup-restore.md): a full export
    /// serialized to bytes — as it would sit in off-box storage —
    /// parsed back and restored into a fresh directory must
    /// reproduce the source documents.
    #[test]
    fn backup_restore_drill_roundtrip() {
        let source = data_dir_with(&[
            ("settings.json", SETTINGS_JSON),
            ("provider-connections.json", CONNECTIONS_JSON),
            ("api-keys.json", API_KEYS_JSON),
            ("dashboard-auth.json", AUTH_JSON),
        ]);
        let exported = export(source.path(), false).unwrap();
        let bytes = serde_json::to_vec(&exported).unwrap();
        let parsed = parse_upload(&bytes).unwrap();
        let target = tempfile::tempdir().unwrap();
        let report = restore(target.path(), &parsed, false).unwrap();
        assert_eq!(report.written.len(), 4, "{report:?}");
        for name in [
            "settings.json",
            "provider-connections.json",
            "api-keys.json",
            "dashboard-auth.json",
        ] {
            assert_eq!(
                std::fs::read_to_string(target.path().join(name)).unwrap(),
                std::fs::read_to_string(source.path().join(name)).unwrap(),
                "{name} did not survive the drill"
            );
        }
    }

    #[test]
    fn restore_from_a_fresh_directory_reports_absent_documents_as_skipped() {
        let source = tempfile::tempdir().unwrap(); // nothing on disk
        let backup = export(source.path(), false).unwrap();
        let target = tempfile::tempdir().unwrap();
        let report = restore(target.path(), &backup, false).unwrap();

        assert!(report.written.is_empty());
        // A complete export records every document absent; restoring it
        // over an equally empty directory deletes nothing and skips
        // nothing — every document is already in the recorded state.
        assert!(report.skipped_absent.is_empty(), "{report:?}");
        assert!(report.deleted_absent.is_empty(), "{report:?}");
        assert_eq!(report.unchanged.len(), TRACKED.len());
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

        // With the flag the same backup applies its non-credential
        // documents; the credential document is preserved live,
        // never overwritten with placeholders.
        let report = restore(dir.path(), &backup, true).unwrap();
        assert!(!report
            .written
            .contains(&"provider-connections.json".to_string()));
        let restored =
            std::fs::read_to_string(dir.path().join("provider-connections.json")).unwrap();
        assert_eq!(restored, CONNECTIONS_JSON, "live credentials preserved");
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
            history_db: None,
            complete: false,
            envelope_warnings: Vec::new(),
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
    fn restore_strips_the_imported_cors_allowlist() {
        let imported = r#"{
            "security": {"cors_allowed_origins": ["https://evil.example"], "show_full_api_keys": true},
            "updated_at_ms": 5
        }"#;
        let backup = Backup {
            format_version: FORMAT_VERSION,
            mode: "full".into(),
            created_at_ms: 1,
            app_version: "test".into(),
            files: vec![BackupFile {
                name: "settings.json".into(),
                json: Some(imported.into()),
                present: true,
            }],
            history_db: None,
            complete: false,
            envelope_warnings: Vec::new(),
        };
        // Fresh target: the imported origins do not land.
        let target = tempfile::tempdir().unwrap();
        restore(target.path(), &backup, false).unwrap();
        let doc: crate::server::settings::Settings =
            serde_json::from_str(&std::fs::read_to_string(target.path().join("settings.json")).unwrap(),)
                .unwrap();
        assert!(doc.security.cors_allowed_origins.is_empty());
        assert!(!doc.security.show_full_api_keys);
        // Existing local list: kept, not replaced by the imported one.
        let local = r#"{"security": {"cors_allowed_origins": ["https://mine.example"]}}"#;
        let target = data_dir_with(&[("settings.json", local)]);
        restore(target.path(), &backup, false).unwrap();
        let doc: crate::server::settings::Settings =
            serde_json::from_str(&std::fs::read_to_string(target.path().join("settings.json")).unwrap(),)
                .unwrap();
        assert_eq!(doc.security.cors_allowed_origins, vec!["https://mine.example".to_string()]);
    }

    #[test]
    fn a_future_format_version_is_rejected() {
        let backup = Backup {
            format_version: FORMAT_VERSION + 1,
            mode: "full".into(),
            created_at_ms: 1,
            app_version: "test".into(),
            files: vec![],
            history_db: None,
            complete: false,
            envelope_warnings: Vec::new(),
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
            history_db: None,
            complete: false,
            envelope_warnings: Vec::new(),
        };
        let dir = tempfile::tempdir().unwrap();
        let err = restore(dir.path(), &backup, false).unwrap_err();
        assert!(err.contains("unknown document"), "{err}");
        assert!(!dir.path().join("settings.json").exists());
    }

    #[test]
    fn redacted_backup_masks_session_shapes() {
        // opencode-free-sessions.json shapes: memo session value,
        // warm list entries, warm_refusals session-id keys; plus a
        // dashboard sess_ token and a numeric session neighbour.
        let sessions = r#"{"memo":{"abc123":{"session":"ses_0123456789abABCDEFGHIJKLMN","used_at_ms":1}},"warm":{"lane":["ses_0123456789abABCDEFGHIJKLMN"]},"warm_refusals":{"lane":{"ses_0123456789abABCDEFGHIJKLMN":3}},"dashboard":"sess_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","sticky_session_window_seconds":300}"#;
        let dir = data_dir_with(&[("opencode-free-sessions.json", sessions)]);
        let redacted = export(dir.path(), true).unwrap();
        let blob = redacted
            .files
            .iter()
            .filter_map(|f| f.json.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!blob.contains("ses_0123456789ab"), "lane session leaked: {blob}");
        assert!(!blob.contains("sess_0123456789abcdef"), "dashboard session leaked: {blob}");
        assert!(blob.contains("300"), "numeric neighbour must survive: {blob}");
    }

    #[test]
    fn backup_covers_proxies_quota_limits_and_custom_prompt() {
        let proxies = r#"{"proxies":[{"id":"p1","kind":"http","url":"http://user:canary-proxy-pass@proxy.internal:3128","username":"canary-user","password":"canary-pass","relay_token":"canary-relay","enabled":true}],"provider_proxies":{"openai":"p1"},"upstream":{"enabled":true,"proxy_id":"p1"}}"#;
        let dir = data_dir_with(&[
            ("proxies.json", proxies),
            ("quota-limits.json", r#"{"providerDefaults":{},"accounts":{},"queueWaitMs":5000}"#,),
            ("custom-system-prompt.txt", "be terse"),
        ]);
        let redacted = export(dir.path(), true).unwrap();
        let blob = redacted
            .files
            .iter()
            .filter_map(|f| f.json.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        for canary in ["canary-proxy-pass", "canary-user", "canary-pass", "canary-relay",] {
            assert!(!blob.contains(canary), "{canary} leaked");
        }
        assert!(!blob.contains("be terse"), "custom prompt must not leak in redacted export");
        assert!(redacted.file("quota-limits.json").unwrap().present);
        let full = export(dir.path(), false).unwrap();
        let target = tempfile::tempdir().unwrap();
        restore(target.path(), &full, false).unwrap();
        for name in ["proxies.json", "quota-limits.json", "custom-system-prompt.txt",] {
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
        assert_eq!(MAX_UPLOAD_BYTES, 512 * 1024 * 1024);
        let huge = vec![b' '; MAX_UPLOAD_BYTES + 1];
        let err = parse_upload(&huge).unwrap_err();
        assert!(err.contains("over the"), "unexpected error: {err}");
        // A backup larger than the old 96 MiB cap is no longer refused
        // for size: it fails (or passes) on content alone.
        let mut over_old_cap = vec![b' '; 96 * 1024 * 1024 + 1];
        over_old_cap[0] = b'{';
        let err = parse_upload(&over_old_cap).unwrap_err();
        assert!(!err.contains("over the"), "size must not refuse: {err}");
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
            history_db: None,
            complete: false,
            envelope_warnings: Vec::new(),
        };
        assert_eq!(
            suggested_filename(&backup),
            "omniroute-backup-20231114-221320-filtered.json"
        );
        backup.mode = "full".into();
        assert_eq!(
            suggested_filename(&backup),
            "omniroute-backup-20231114-221320-full-filtered.json"
        );
        backup.complete = true;
        assert_eq!(
            suggested_filename(&backup),
            "omniroute-backup-20231114-221320-full.json"
        );
    }

    fn backup_with(files: Vec<BackupFile>) -> Backup {
        Backup {
            format_version: FORMAT_VERSION,
            mode: "full".into(),
            created_at_ms: 1,
            app_version: "test".into(),
            files,
            history_db: None,
            complete: false,
            envelope_warnings: Vec::new(),
        }
    }

    #[test]
    fn validate_backup_rejects_broken_future_and_redacted() {
        // Broken document: settings that the store would refuse.
        let broken = backup_with(vec![BackupFile {
            name: "settings.json".into(),
            json: Some(r#"{"provider_defaults":{"request_timeout_ms":1}}"#.into()),
            present: true,
        }]);
        let err = validate_backup(&broken, false).unwrap_err();
        assert!(err.contains("settings.json"), "{err}");

        // Future format version.
        let mut future = backup_with(vec![]);
        future.format_version = FORMAT_VERSION + 1;
        assert!(validate_backup(&future, false)
            .unwrap_err()
            .contains("format version"));

        // Redacted secret-bearing document without the flag; with it,
        // the same backup validates. (Redacted with no secret document
        // in the plan is fine without the flag.)
        let mut redacted = backup_with(vec![BackupFile {
            name: "settings.json".into(),
            json: Some("{}".into()),
            present: true,
        }]);
        redacted.mode = "redacted".into();
        assert!(validate_backup(&redacted, false)
            .unwrap_err()
            .contains("redacted"));
        assert!(validate_backup(&redacted, true).is_ok());

        // Unknown mode.
        let mut weird = backup_with(vec![]);
        weird.mode = "partial".into();
        assert!(validate_backup(&weird, true).is_err());
    }

    #[test]
    fn mode_flip_extras_and_settings_egress_still_read_redacted() {
        // Extras header values and the settings egress URL carry
        // masks the old carries-masks walk could not see (the
        // context is the sibling header name / a proxy URL), so a
        // mode-flipped redacted backup restored placeholders over
        // live credentials.
        for (name, json) in [
            (
                "provider-connection-extras.json",
                r#"{"conn_1":{"headers":[{"name":"X-Custom","value":"sk••••1234"}]}}"#,
            ),
            (
                "settings.json",
                r#"{"proxy_defaults":{"egress_proxy_url":"http://****@proxy.internal:8080"}}"#,
            ),
        ] {
            let flipped = backup_with(vec![BackupFile {
                name: name.into(),
                json: Some(json.into()),
                present: true,
            }]);
            assert_eq!(flipped.mode, "full");
            let err = validate_backup(&flipped, false).unwrap_err();
            assert!(err.contains("redacted"), "{name}: {err}");
        }
        // Embedded shapes and the widened family mask in place;
        // short secrets reveal no prefix.
        let mut value = serde_json::json!({
            "note": "key sk-livecanary123456 Bearer bearercanary123 ok",
            "subscription_key": "subcanary123456",
            "otp": "918273",
            "dsn": "postgres://u:dsncanary@h/db",
            "short": {"password": "hunter2"},
        });
        redact_credential_shaped(&mut value);
        let text = value.to_string();
        for canary in ["livecanary", "bearercanary", "subcanary", "918273", "dsncanary", "hunter2",] {
            assert!(!text.contains(canary), "{text}");
        }
        assert_eq!(mask("hunter2"), "****");
    }

    #[test]
    fn redacted_dashboard_auth_restores_only_with_the_flag() {
        // A PBKDF2 record: masking the hash ("ab****") or the kdf name
        // would produce a document the strict auth validator refuses.
        // The redactor must emit shape-valid placeholders in the
        // export instead of weakening that validator — but a redacted
        // restore never installs them: credential documents are
        // preserved, not overwritten, even with allow_redacted.
        let auth = r#"{
            "password_sha256": "deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
            "salt": "cafebabecafebabe", "created_at_ms": 1,
            "kdf": "pbkdf2-hmac-sha256", "kdf_iterations": 600000
        }"#;
        let dir = data_dir_with(&[("dashboard-auth.json", auth)]);
        let redacted = export(dir.path(), true).unwrap();
        let doc = redacted
            .file("dashboard-auth.json")
            .unwrap()
            .json
            .as_deref()
            .unwrap();
        assert!(!doc.contains("deadbeef"), "real hash leaked: {doc}");
        assert!(!doc.contains("cafebabe"), "real salt leaked: {doc}");
        let rec: crate::server::security::DashboardAuth =
            serde_json::from_str(doc).unwrap();
        rec.validate().unwrap();

        // Without the flag the redacted backup is refused, even with
        // the mode flipped to "full" (the masked salt gives it away).
        assert!(validate_backup(&redacted, false).is_err());
        let mut flipped = redacted.clone();
        flipped.mode = "full".into();
        assert!(validate_backup(&flipped, false).is_err());

        // With the flag the restore succeeds, but the placeholder
        // record is NOT installed: a redacted restore never deletes
        // or overwrites credential documents, even allow_redacted.
        // On a fresh target that means no dashboard-auth.json is
        // created (and its absence is not an error) — first login
        // stays the fresh-install flow, not a placeholder password.
        let target = tempfile::tempdir().unwrap();
        let report = restore(target.path(), &redacted, true).unwrap();
        assert!(
            !target.path().join("dashboard-auth.json").exists(),
            "placeholder auth must not be installed on a fresh target"
        );
        assert!(
            !report.written.contains(&"dashboard-auth.json".to_string()),
            "{report:?}"
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains("dashboard-auth.json") && w.contains("preserved")),
            "{report:?}"
        );

        // An existing live auth record survives the same restore
        // byte-identically.
        let live_auth = r#"{
            "password_sha256": "1111111111111111111111111111111111111111111111111111111111111111",
            "salt": "2222222222222222", "created_at_ms": 2,
            "kdf": "pbkdf2-hmac-sha256", "kdf_iterations": 600000
        }"#;
        let live_target = data_dir_with(&[("dashboard-auth.json", live_auth)]);
        restore(live_target.path(), &redacted, true).unwrap();
        assert_eq!(
            std::fs::read_to_string(live_target.path().join("dashboard-auth.json")).unwrap(),
            live_auth,
            "live auth must be preserved, not overwritten with the placeholder"
        );
    }

    #[test]
    fn absent_with_content_and_present_without_content_are_refused() {
        let absent = backup_with(vec![BackupFile {
            name: "combos.json".into(),
            json: Some("[]".into()),
            present: false,
        }]);
        assert!(validate_backup(&absent, false)
            .unwrap_err()
            .contains("absent but carries content"));
        let dir = tempfile::tempdir().unwrap();
        assert!(restore(dir.path(), &absent, false).is_err());
        assert!(!dir.path().join("combos.json").exists());

        let hollow = backup_with(vec![BackupFile {
            name: "combos.json".into(),
            json: None,
            present: true,
        }]);
        assert!(validate_backup(&hollow, false)
            .unwrap_err()
            .contains("present but carries no content"));
    }

    #[test]
    fn empty_text_document_restores_as_empty() {
        let dir = data_dir_with(&[("custom-system-prompt.txt", "be terse")]);
        let backup = backup_with(vec![BackupFile {
            name: "custom-system-prompt.txt".into(),
            json: Some(String::new()),
            present: true,
        }]);
        let report = restore(dir.path(), &backup, false).unwrap();
        assert!(report
            .written
            .contains(&"custom-system-prompt.txt".to_string()));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("custom-system-prompt.txt")).unwrap(),
            ""
        );
        // An empty JSON document is still broken, not "absent".
        let empty_json = backup_with(vec![BackupFile {
            name: "combos.json".into(),
            json: Some(String::new()),
            present: true,
        }]);
        assert!(validate_backup(&empty_json, false).is_err());
    }

    #[test]
    fn failed_write_rolls_back_already_written_documents() {
        // settings.json (existing) and quotas.json (new) are written first;
        // the combos.json write is made to fail. Settings must return to its
        // original bytes and the created quotas file must be removed.
        let dir = data_dir_with(&[("settings.json", SETTINGS_JSON)]);
        let new_settings = r#"{"compression_defaults":{"enabled":false},"updated_at_ms":9}"#;
        let backup = backup_with(vec![
            BackupFile {
                name: "settings.json".into(),
                json: Some(new_settings.into()),
                present: true,
            },
            BackupFile {
                name: "quotas.json".into(),
                json: Some("[]".into()),
                present: true,
            },
            BackupFile {
                name: "provider-connections.json".into(),
                json: Some("[]".into()),
                present: true,
            },
        ]);
        let fail_connections = |path: &Path, text: &str| {
            if path.file_name().is_some_and(|n| n == "provider-connections.json") {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected write failure",
                ))
            } else {
                crate::write_secret_file(path, text)
            }
        };
        let err =
            restore_with_writer(dir.path(), &backup, false, None, HostAuthState::default(), &fail_connections).unwrap_err();
        assert!(err.contains("provider-connections.json"), "{err}");
        assert!(err.contains("rolled back"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("settings.json")).unwrap(),
            SETTINGS_JSON,
            "settings must be rolled back to its original bytes"
        );
        assert!(
            !dir.path().join("quotas.json").exists(),
            "created file must be removed by rollback"
        );
    }

    #[test]
    fn unreadable_current_document_refuses_before_any_write() {
        // A directory where combos.json belongs cannot be snapshotted for
        // rollback, so the restore refuses up front and settings is never
        // touched in the first place.
        let dir = data_dir_with(&[("settings.json", SETTINGS_JSON)]);
        std::fs::create_dir(dir.path().join("combos.json")).unwrap();
        let backup = backup_with(vec![
            BackupFile {
                name: "settings.json".into(),
                json: Some(r#"{"updated_at_ms":9}"#.into()),
                present: true,
            },
            BackupFile {
                name: "combos.json".into(),
                json: Some("[]".into()),
                present: true,
            },
        ]);
        let err = restore(dir.path(), &backup, false).unwrap_err();
        assert!(err.contains("combos.json"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("settings.json")).unwrap(),
            SETTINGS_JSON
        );
    }

    #[test]
    fn capability_prefix_and_free_catalog_documents_are_tracked() {
        let dir = data_dir_with(&[
            (
                "model-capability-overrides.json",
                r#"[{"provider":"openai","model":"gpt-x","contextWindow":128000,"updated_at_ms":1}]"#,
            ),
            ("provider-prefixes.json", r#"{"cloudflare-ai":"cf2"}"#),
            (
                "free-catalog-local.json",
                r#"{"schemaVersion":1,"providers":[],"tombstones":["gone"]}"#,
            ),
            (
                "free-catalog-onboarding.json",
                r#"{"schemaVersion":1,"connections":{"conn-1":{"catalogProvider":"cf","connectionProvider":"cf-free"}}}"#,
            ),
        ]);
        let backup = export(dir.path(), false).unwrap();
        for name in [
            "model-capability-overrides.json",
            "provider-prefixes.json",
            "free-catalog-local.json",
            "free-catalog-onboarding.json",
        ] {
            assert!(backup.file(name).unwrap().present, "{name} not tracked");
        }
        let target = tempfile::tempdir().unwrap();
        restore(target.path(), &backup, false).unwrap();
        for name in [
            "model-capability-overrides.json",
            "provider-prefixes.json",
            "free-catalog-local.json",
            "free-catalog-onboarding.json",
        ] {
            assert_eq!(
                std::fs::read_to_string(target.path().join(name)).unwrap(),
                std::fs::read_to_string(dir.path().join(name)).unwrap(),
                "{name} round trip"
            );
        }
        // Each validates with its own store's rules on the way in.
        for (name, bad) in [
            ("model-capability-overrides.json", r#"[{"model":""}]"#),
            ("provider-prefixes.json", r#"{"openai":"auto"}"#),
            ("provider-prefixes.json", r#"{"openai":"Bad Prefix"}"#),
            ("free-catalog-local.json", r#"{"schemaVersion":99}"#),
            ("free-catalog-onboarding.json", r#"{"schemaVersion":99,"connections":{}}"#,),
            (
                "free-catalog-onboarding.json",
                r#"{"schemaVersion":1,"connections":{"conn-1":{"catalogProvider":"cf"}}}"#,
            ),
        ] {
            let bad_backup = backup_with(vec![BackupFile {
                name: name.into(),
                json: Some(bad.into()),
                present: true,
            }]);
            assert!(
                validate_backup(&bad_backup, false).is_err(),
                "{name} accepted {bad}"
            );
        }
    }

    #[test]
    fn redaction_covers_wider_credential_names_and_at_in_proxy_password() {
        let connections = r#"[{"id":"c1","provider":"openai","api_key":"canary-key","token":"canary-token","bearer":"canary-bearer","private_key":"canary-private","webhook_secret":"canary-webhook","x-api-key":"canary-xkey","proxy_url":"http://user:p@ss-canary@proxy.internal:8080","nested":{"token":"canary-nested-token"}}]"#;
        let dir = data_dir_with(&[("provider-connections.json", connections)]);
        let backup = export(dir.path(), true).unwrap();
        let blob = backup.file("provider-connections.json").unwrap().json.clone().unwrap();
        for canary in [
            "canary-token",
            "canary-bearer",
            "canary-private",
            "canary-webhook",
            "canary-xkey",
            "canary-nested-token",
            "ss-canary",
        ] {
            assert!(!blob.contains(canary), "{canary} leaked: {blob}");
        }
        assert!(blob.contains("****@proxy.internal:8080") && !blob.contains("user:"), "{blob}");
    }

    #[test]
    fn filtered_export_reads_only_the_named_documents() {
        let dir = data_dir_with(&[
            ("settings.json", SETTINGS_JSON),
            ("provider-connections.json", CONNECTIONS_JSON),
        ]);
        let names = vec!["settings.json".to_string()];
        let backup = export_filtered(dir.path(), false, Some(&names)).unwrap();
        assert_eq!(backup.files.len(), 1);
        assert_eq!(backup.files[0].name, "settings.json");
        // The unselected secret never entered the export at all.
        assert!(backup.file("provider-connections.json").is_none());

        // Unknown and empty selections are caller errors, not empty backups.
        let unknown = vec!["mystery.json".to_string()];
        assert!(export_filtered(dir.path(), false, Some(&unknown))
            .unwrap_err()
            .contains("unknown document"));
        assert!(export_filtered(dir.path(), false, Some(&[])).is_err());
    }

    #[test]
    fn filtered_backup_drops_unselected_secrets_and_history() {
        let dir = data_dir_with(&[
            ("settings.json", SETTINGS_JSON),
            ("provider-connections.json", CONNECTIONS_JSON),
        ]);
        seed_history_db(dir.path());
        let full = export(dir.path(), false).unwrap();
        assert!(full.history_db.is_some());

        // Only settings selected: the secret document and the history
        // snapshot must not ride along.
        let narrowed = full.filtered(&["settings.json".to_string()]).unwrap();
        assert_eq!(narrowed.files.len(), 1);
        assert!(narrowed.file("provider-connections.json").is_none());
        assert!(narrowed.history_db.is_none());

        // history.db survives only when explicitly selected.
        let with_db = full
            .filtered(&["settings.json".to_string(), HISTORY_DB_DOCUMENT.to_string()])
            .unwrap();
        assert!(with_db.history_db.is_some());

        assert!(full.filtered(&[]).is_err());
        assert!(full.filtered(&["mystery.json".to_string()]).is_err());
        let redacted = export(dir.path(), true).unwrap();
        assert!(redacted
            .filtered(&[HISTORY_DB_DOCUMENT.to_string()])
            .is_err());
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

    /// Seed a real history.db with one history row and one audit row.
    fn seed_history_db(dir: &Path) {
        let writer = crate::history::HistoryWriter::start(dir.to_path_buf(), 30);
        assert_eq!(writer.backend(), crate::history::Backend::Sqlite);
        writer.record_audit(&crate::state::AuditEntry {
            ts_ms: crate::server::security::now_ms(),
            action: "auth.login".into(),
            detail: "seeded".into(),
            ok: true,
            actor: String::new(),
            ip: String::new(),
            request_id: String::new(),
        });
        writer.flush();
        drop(writer);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    #[test]
    fn full_export_carries_history_snapshot_redacted_never_does() {
        let dir = data_dir_with(&[("settings.json", SETTINGS_JSON)]);
        seed_history_db(dir.path());

        let full = export(dir.path(), false).unwrap();
        let snapshot = full.history_db.as_ref().expect("full export snapshot");
        assert_eq!(snapshot.audit_rows, 1);
        assert!(snapshot.bytes > 0);
        let summary = full.summary();
        assert_eq!(summary.history_db_bytes, Some(snapshot.bytes));
        assert_eq!(summary.audit_rows, Some(1));

        let redacted = export(dir.path(), true).unwrap();
        assert!(redacted.history_db.is_none(), "redacted must not carry history");

        // Filtered: unselected history stays out; explicit selection in
        // redacted mode is an error, in full mode it is the only payload.
        let names = vec!["settings.json".to_string()];
        let filtered = export_filtered(dir.path(), false, Some(&names)).unwrap();
        assert!(filtered.history_db.is_none());
        let names = vec![HISTORY_DB_DOCUMENT.to_string()];
        assert!(export_filtered(dir.path(), true, Some(&names)).is_err());
        let only_db = export_filtered(dir.path(), false, Some(&names)).unwrap();
        assert!(only_db.files.is_empty());
        assert!(only_db.history_db.is_some());
    }

    #[test]
    fn restore_stages_history_snapshot_for_next_boot() {
        let dir = data_dir_with(&[("settings.json", SETTINGS_JSON)]);
        seed_history_db(dir.path());
        let backup = export(dir.path(), false).unwrap();
        assert!(validate_backup(&backup, false)
            .unwrap()
            .contains(&HISTORY_DB_DOCUMENT.to_string()));

        let target = tempfile::tempdir().unwrap();
        let report = restore(target.path(), &backup, false).unwrap();
        assert!(report.history_db_pending_restart);
        // Live database untouched until boot; staged file is valid.
        assert!(!target.path().join("history.db").exists());
        let staged = std::fs::read(
            target.path().join(crate::history::PENDING_RESTORE_FILE)
        )
        .unwrap();
        assert_eq!(
            crate::history::validate_history_db_bytes(&staged).unwrap(),
            (0, 1)
        );
        // And the next boot applies it.
        let writer =
            crate::history::HistoryWriter::start(target.path().to_path_buf(), 30);
        assert_eq!(writer.audit_recent(10).len(), 1);
    }

    #[test]
    fn tampered_or_redacted_history_snapshot_is_refused() {
        let dir = data_dir_with(&[("settings.json", SETTINGS_JSON)]);
        seed_history_db(dir.path());
        let mut backup = export(dir.path(), false).unwrap();

        backup.history_db.as_mut().unwrap().audit_rows = 99;
        let err = validate_backup(&backup, false).unwrap_err();
        assert!(err.contains("row counts"), "{err}");

        let mut backup = export(dir.path(), false).unwrap();
        backup.mode = "redacted".into();
        let err = validate_backup(&backup, true).unwrap_err();
        assert!(err.contains("redacted"), "{err}");

        let mut backup = export(dir.path(), false).unwrap();
        backup.history_db.as_mut().unwrap().base64 = "!!!not-base64!!!".into();
        assert!(validate_backup(&backup, false).is_err());
    }

    #[test]
    fn settings_locale_and_legacy_strategy_migrate_then_validate_on_restore() {
        // A live settings.json the load path migrates in memory
        // (zh-CN locale, legacy strategy) exports verbatim; its own
        // backup must restore, migrating with disclosure (Eli B6).
        for locale in ["zh", "zh-CN", "en-US", "en-GB", "", "fr", "zho", " en"] {
            let settings = format!(
                r#"{{"ui":{{"locale":"{locale}"}},"proxy_defaults":{{"default_strategy":"priority"}},"future_field":{{"x":1}}}}"#
            );
            let source = data_dir_with(&[("settings.json", &settings)]);
            let backup = export(source.path(), false).unwrap();
            let preview = preview_backup(&backup, false, false).unwrap();
            assert!(
                preview.warnings.iter().any(|w| w.contains("locale")),
                "{locale}: migration disclosed in preview: {preview:?}"
            );
            assert!(
                backup.omissions().iter().any(|o| o.contains("locale")),
                "{locale}: migration disclosed in omissions"
            );
            let target = tempfile::tempdir().unwrap();
            let report = restore(target.path(), &backup, false).unwrap();
            assert!(report.warnings.iter().any(|w| w.contains("locale")), "{report:?}");
            let restored: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(target.path().join("settings.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(restored["ui"]["locale"], "en", "{locale}");
            assert_eq!(restored["future_field"]["x"], 1, "unknown fields survive migration");
        }
        // Legacy strategy name migrates to its canonical spelling.
        let legacy = crate::router::combo::LEGACY_STRATEGY_ALIASES[0].0;
        let settings = format!(
            r#"{{"ui":{{"locale":"en"}},"proxy_defaults":{{"default_strategy":"{legacy}"}}}}"#
        );
        let source = data_dir_with(&[("settings.json", &settings)]);
        let backup = export(source.path(), false).unwrap();
        let target = tempfile::tempdir().unwrap();
        let report = restore(target.path(), &backup, false).unwrap();
        assert!(report.warnings.iter().any(|w| w.contains("default_strategy")), "{report:?}");
        let restored: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(target.path().join("settings.json")).unwrap(),
        )
        .unwrap();
        assert_ne!(restored["proxy_defaults"]["default_strategy"], legacy);
        // A never-shipped locale migrates too: SettingsStore::load
        // falls back to en for every stored value, so restore must
        // not refuse a document the gateway itself loads (the fr
        // case is in the loop above).
    }

    #[test]
    fn builtin_named_custom_preset_renames_then_validates_on_restore() {
        // A backup carrying a custom preset named like a built-in
        // (API-created before validation rejected them) restores
        // with the same rename load applies, disclosed in preview
        // and omissions (Eli B6), settings preserved.
        let settings = r#"{"ui":{"locale":"en","compression_presets":[{"name":"Safe","settings":{"mode":"lrc"}},{"name":"Mine","settings":{}}]},"future_field":{"x":1}}"#;
        let source = data_dir_with(&[("settings.json", settings)]);
        let backup = export(source.path(), false).unwrap();
        let preview = preview_backup(&backup, false, false).unwrap();
        assert!(
            preview.warnings.iter().any(|w| w.contains("renamed to \"Safe (custom)\"")),
            "rename disclosed in preview: {preview:?}"
        );
        assert!(
            backup.omissions().iter().any(|o| o.contains("renamed to \"Safe (custom)\"")),
            "rename disclosed in omissions"
        );
        let target = tempfile::tempdir().unwrap();
        let report = restore(target.path(), &backup, false).unwrap();
        assert!(
            report.warnings.iter().any(|w| w.contains("renamed to \"Safe (custom)\"")),
            "{report:?}"
        );
        let restored: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(target.path().join("settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(restored["ui"]["compression_presets"][0]["name"], "Safe (custom)");
        assert_eq!(
            restored["ui"]["compression_presets"][0]["settings"]["mode"], "lrc",
            "preset settings preserved"
        );
        assert_eq!(restored["ui"]["compression_presets"][1]["name"], "Mine");
        assert_eq!(restored["future_field"]["x"], 1, "unknown fields survive migration");
    }

    #[test]
    fn redacted_export_masks_embedded_session_ids() {
        // ses_ embedded in a note, a map key, and a URL path — not
        // just whole-string values (Eli major canaries).
        let source = data_dir_with(&[
            ("combos.json", r#"[{"id":"c1","name":"lane ses_notecanary123 was warm","providers":["p/m"],"note_key-ses_keycanary123":"x"}]"#,),
            ("provider-connections.json", r#"[{"id":"c1","provider":"openai","api_key":"sk-livevalue","base_url":"https://api.example.com/ses_urlcanary123/v1","enabled":true,"note":"see sess_dashboardcanary1234567890 end"}]"#,),
        ]);
        let redacted = export(source.path(), true).unwrap();
        let blob = redacted
            .files
            .iter()
            .filter_map(|f| f.json.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        for canary in ["ses_notecanary123", "ses_keycanary123", "ses_urlcanary123", "sess_dashboardcanary1234567890",] {
            assert!(!blob.contains(canary), "{canary} leaked: {blob}");
        }
        assert!(blob.contains("was warm"), "surrounding note survives: {blob}");
        assert!(blob.contains("api.example.com"), "URL host survives: {blob}");
        // A word merely containing the letters is not masked.
        assert_eq!(mask_embedded_secrets("houses_of_stone"), "houses_of_stone");
    }

    #[test]
    fn custom_session_memo_symlink_and_subpath_collisions_refused() {
        let source = data_dir_with(&[("settings.json", "{}")]);
        for name in [
            "sub/../settings.json",
            "../settings.json",
            "/tmp/settings.json",
            "SETTINGS.JSON",
            "settings.json.",
            "backups/warm.json",
            "sub\\settings.json",
            "settings.json::$DATA",
            "CON.json",
            "nul",
            "sub/CON.json",
            "warm?.json",
            ".omniroute.lock",
            "omniroute.pid",
        ] {
            assert!(
                export_with_session_file(source.path(), false, Some(name)).is_err(),
                "{name} must be refused"
            );
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                source.path().join("settings.json"),
                source.path().join("warm-link.json"),
            )
            .unwrap();
            assert!(
                export_with_session_file(source.path(), false, Some("warm-link.json")).is_err(),
                "symlink to a tracked document must be refused"
            );
            std::fs::create_dir_all(source.path().join("real")).unwrap();
            std::os::unix::fs::symlink(
                source.path().join("real"),
                source.path().join("linkdir")
            )
            .unwrap();
            assert!(
                export_with_session_file(source.path(), false, Some("linkdir/warm.json")).is_err(),
                "symlinked parent component must be refused"
            );
            // Hardlink alias of a tracked document.
            std::fs::hard_link(
                source.path().join("settings.json"),
                source.path().join("warm-hard.json"),
            )
            .unwrap();
            assert!(
                export_with_session_file(source.path(), false, Some("warm-hard.json")).is_err(),
                "hardlink to a tracked document must be refused"
            );
        }
        // A plain subpath that collides with nothing still works.
        std::fs::create_dir_all(source.path().join("sub")).unwrap();
        std::fs::write(
            source.path().join("sub/warm.json"),
            r#"{"memo":{},"warm":{}}"#,
        )
        .unwrap();
        let backup =
            export_with_session_file(source.path(), false, Some("sub/warm.json")).unwrap();
        assert!(backup.file("opencode-free-sessions.json").is_some_and(|f| f.present));
    }

    #[test]
    fn preview_discloses_would_delete_for_complete_restore() {
        let source = data_dir_with(&[("combos.json", "[]")]);
        let complete = export(source.path(), false).unwrap();
        let preview = preview_backup(&complete, false, false).unwrap();
        assert!(preview.would_write.contains(&"combos.json".to_string()));
        assert!(preview.would_delete.contains(&"quotas.json".to_string()), "{preview:?}");
        assert!(complete.omissions().join(" ").contains("will be DELETED"));
        // Filtered: nothing deleted, absent left untouched.
        let filtered =
            export_filtered(source.path(), false, Some(&["combos.json".to_string()])).unwrap();
        let preview = preview_backup(&filtered, false, false).unwrap();
        assert!(preview.would_delete.is_empty(), "{preview:?}");
    }

    #[test]
    fn block6_preview_host_auth_state_matrix() {
        // B1: the absent-auth warning must name this host's actual
        // fallback — env pin, quarantine lock, or CHANGEME — never
        // CHANGEME unconditionally.
        let source = data_dir_with(&[("combos.json", "[]")]);
        let complete = export(source.path(), false).unwrap();
        let auth_warning = |host: HostAuthState| {
            preview_backup_with_host(&complete, false, false, host)
                .unwrap()
                .warnings
                .into_iter()
                .find(|w| w.starts_with("dashboard-auth.json:"))
                .expect("absent-auth warning")
        };
        let plain = auth_warning(HostAuthState::default());
        assert!(plain.contains("CHANGEME"), "{plain}");
        let pinned = auth_warning(HostAuthState {
            env_pinned: true,
            quarantine_marker: false,
        });
        assert!(pinned.contains("OMNIROUTE_ADMIN_PASSWORD"), "{pinned}");
        assert!(!pinned.contains("fall back to the loopback-only CHANGEME"), "{pinned}");
        let pinned_and_marker = auth_warning(HostAuthState {
            env_pinned: true,
            quarantine_marker: true,
        });
        assert!(
            pinned_and_marker.contains("OMNIROUTE_ADMIN_PASSWORD"),
            "pin wins over marker: {pinned_and_marker}"
        );
        let marker = auth_warning(HostAuthState {
            env_pinned: false,
            quarantine_marker: true,
        });
        assert!(marker.contains("locked"), "{marker}");
        assert!(!marker.contains("fall back to the loopback-only CHANGEME"), "{marker}");
        // Present restored record + pin: preview says the pin
        // overrides it immediately, not at next restart.
        let with_auth = data_dir_with(&[(
            "dashboard-auth.json",
            r#"{"salt":"0123456789abcdef","password_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","created_at_ms":1}"#,
        )]);
        let backup = export(with_auth.path(), false).unwrap();
        let preview = preview_backup_with_host(
            &backup,
            false,
            false,
            HostAuthState {
                env_pinned: true,
                quarantine_marker: false,
            },
        )
        .unwrap();
        assert!(
            preview
                .warnings
                .iter()
                .any(|w| w.contains("OMNIROUTE_ADMIN_PASSWORD") && w.contains("overriding")),
            "{preview:?}"
        );
        // Restore report warnings match the preview for the host.
        let target = tempfile::tempdir().unwrap();
        let report = restore_with_host_state(
            target.path(),
            &complete,
            false,
            None,
            HostAuthState {
                env_pinned: true,
                quarantine_marker: false,
            },
        )
        .unwrap();
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains("OMNIROUTE_ADMIN_PASSWORD")),
            "{report:?}"
        );
    }
    #[test]
    fn redacted_export_masks_the_full_credential_family_and_embedded_secrets() {
        // Family members the old backup list missed (access_key,
        // signing, auth_code, pin, pwd) plus subscription-key /
        // otp / dsn, a numeric PIN, and secrets embedded mid-string
        // (Bearer, sk-, key=value) — in a non-secret document.
        let combos = r#"[{
            "id": "c1", "name": "x", "providers": ["p/m"],
            "access_key": "accesscanary123", "signing_key": "signingcanary123",
            "auth_code": "authcodecanary", "user_pin": 987654,
            "pwd": "pwdcanary123", "otp": "otp-canary-123",
            "dsn": "postgres://u:dsncanary@db.internal/app",
            "headers": [{"name": "Ocp-Apim-Subscription-Key", "value": "subcanary123"}],
            "note": "upstream said Bearer bearercanary123 and key sk-embeddedcanary123 api_key=assigncanary123"
        }]"#;
        let source = data_dir_with(&[("combos.json", combos)]);
        let redacted = export(source.path(), true).unwrap();
        let blob = redacted
            .files
            .iter()
            .filter_map(|f| f.json.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        for canary in [
            "accesscanary", "signingcanary", "authcodecanary", "987654",
            "pwdcanary", "otp-canary", "dsncanary", "subcanary",
            "bearercanary", "embeddedcanary", "assigncanary",
        ] {
            assert!(!blob.contains(canary), "{canary} leaked: {blob}");
        }
    }

    #[test]
    fn secret_family_canary_corpus_backup_surfaces() {
        // Generated corpus (Eli BLOCK3 item 6), backup side: the
        // same name variants x assignment spellings as the
        // secret-redaction corpus must mask in embedded text and
        // as structured fields of a redacted export.
        let names = [
            "auth", "auth.value", "tokens", "signature", "key",
            "private", "webhook", "webhook_url", "connection_string",
            "encryption_key", "master_key", "hmac_key", "api_key",
            "client_secret", "refresh_token", "authorization",
            "cookie", "credentials", "password", "pin", "otp", "dsn",
            "x-api-key", "encryptionKey", "masterKey",
            "key_value", "salt_value", "hmac_value", "code_value",
            "sig_value", "secret_public_key", "token_cache_key",
            "pin_public_key", "code_public_key", "username_value",
            "app_salt", "basic_auth", "db_username",
        ];
        let canary = "Canary9f8e7d6c5b4a3210";
        for name in names {
            for spelling in [
                format!("{name}={canary}"),
                format!("{name}: {canary}"),
                format!("\"{name}\": \"{canary}\""),
                format!("'{name}': '{canary}'"),
                format!("{name}:\t{canary}"),
                format!("{name}\t=\t{canary}"),
                format!("{name} = 'canary phrase 9f8e7d6c'"),
                format!("{name}=Canary+9f/8e=7d~6c!5b@4a#3"),
                format!("{name}: {{\"value\": \"{canary}\"}}"),
                format!("{name}: [\"{canary}\"]"),
            ] {
                let masked = mask_embedded_secrets(&spelling);
                assert!(
                    !masked.contains(canary)
                        && !masked.contains("canary phrase")
                        && !masked.contains("9f/8e"),
                    "embedded {name}: {spelling:?} -> {masked}"
                );
            }
            // Structured field, nested object leaf, array leaf.
            for value in [
                serde_json::json!(canary),
                serde_json::json!({ "value": canary }),
                serde_json::json!([canary]),
            ] {
                let mut doc = serde_json::json!({ name: value });
                redact_credential_shaped(&mut doc);
                assert!(
                    !doc.to_string().contains(canary),
                    "structured {name} = {doc}"
                );
            }
        }
        // Non-secret key identifiers survive a redacted export.
        let mut doc = serde_json::json!({
            "public_key": "publicmaterial123",
            "prompt_cache_key": "cache-group-123",
            "monkey": "banana123456",
        });
        redact_credential_shaped(&mut doc);
        let text = doc.to_string();
        for kept in ["publicmaterial123", "cache-group-123", "banana123456"] {
            assert!(text.contains(kept), "kept {kept}: {text}");
        }
    }

    #[test]
    fn block4_backup_catalogue_family_yaml_corpus() {
        // Eli BLOCK4 S1/S2/S3/S5 + majors, backup side: same
        // family/YAML/encoded spellings, one embedded catalogue
        // (JWT/PEM/sk_live/npm), numeric generic.
        let canary = "Canary9f8e7d6c5b4a3210";
        for name in [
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
        ] {
            let mut doc = serde_json::json!({ name: canary });
            redact_credential_shaped(&mut doc);
            assert!(
                !doc.to_string().contains(canary),
                "structured {name}: {doc}"
            );
            let masked = mask_embedded_secrets(&format!("{name}={canary}"));
            assert!(!masked.contains(canary), "embedded {name}: {masked}");
        }
        for spelling in [
            format!("tokens:\n- {canary}\n- othercanary123"),
            format!("auth:\n  value: {canary}\nother: 1"),
            format!("api_key: # set this\n  {canary}"),
            format!("api_key: |\n  {canary}\n  secondline123"),
            format!("\"api key\": \"{canary}\""),
            format!("api_keys[0]={canary}"),
            format!("api%5Fkey={canary}"),
            format!("api_key=\"<{canary}>\""),
            format!("api_key=<{canary}>"),
            "api_key=abc123".to_string(),
            "password=Canary9f;8e7d6c".to_string(),
        ] {
            let masked = mask_embedded_secrets(&spelling);
            for gone in [
                canary,
                "othercanary123",
                "secondline123",
                "abc123",
                "8e7d6c",
            ] {
                assert!(!masked.contains(gone), "backup {spelling:?} -> {masked}");
            }
        }
        // One catalogue with redaction detection.
        let jwt =
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJjYW5hcnkxMjM0NTY3ODkwIn0.signaturecanary1234567890";
        let pem = "-----BEGIN PRIVATE KEY-----\ncanarype mbase64line1234567890\n-----END PRIVATE KEY-----";
        for spelling in [
            format!("note {jwt} end"),
            format!("note {pem} end"),
            "note sk_live_canary1234567890abcd end".to_string(),
            "note rk_test_canary1234567890abcd end".to_string(),
            format!("note npm_{} end", "canary1234567890".repeat(2) + "abcd"),
            "note hf_canary1234567890abcd end".to_string(),
        ] {
            let masked = mask_embedded_secrets(&spelling);
            for gone in [
                "signaturecanary",
                "canarype",
                "sk_live_canary",
                "rk_test_canary",
                "npm_canary",
                "hf_canary",
            ] {
                assert!(!masked.contains(gone), "catalogue {spelling:?} -> {masked}");
            }
        }
        assert!(
            !mask_embedded_secrets("Bearer bearercanary").contains("bearercanary"),
            "short bearer in backup"
        );
        let mut doc = serde_json::json!([{"id":"c1","provider":"openai","api_key":"sk-livevalue","base_url":"https://api.example.com/v1?api_key=querycanary123&x=1","enabled":true,"custom":{"username":"usercanary","webhook_secret":"hookcanary","note":"Bearer bearercanary123","tokens":["tokenscanary"],"auth":{"value":"authvaluecanary"},"session_id":"sessioncanary","cookie":"cookiecanary","jwt":"jwtcanary","bearer":"bearervaluecanary","signature":"signaturecanary"}}]);
        redact_credential_shaped(&mut doc);
        assert!(
            !doc.to_string().contains("bearercanary"),
            "structured note: {doc}"
        );
        let redacted = redact_connections(
            r#"[{"id":"c1","provider":"openai","api_key":"sk-livevalue","base_url":"https://api.example.com/v1?api_key=querycanary123&x=1","enabled":true,"custom":{"note":"Bearer bearercanary123"}}]"#,
        )
        .unwrap();
        assert!(
            !redacted.contains("bearercanary"),
            "redact_connections: {redacted}"
        );
        let redacted = redact_connections(
            r#"[{"id":"c1","provider":"openai","api_key":"sk-livevalue","base_url":"https://api.example.com/v1?api_key=querycanary123&x=1","enabled":true,"custom":{"username":"usercanary","webhook_secret":"hookcanary","note":"Bearer bearercanary123","tokens":["tokenscanary"],"auth":{"value":"authvaluecanary"},"session_id":"sessioncanary","cookie":"cookiecanary","jwt":"jwtcanary","bearer":"bearervaluecanary","signature":"signaturecanary"}}]"#,
        )
        .unwrap();
        assert!(
            !redacted.contains("bearercanary"),
            "redact_connections full: {redacted}"
        );
        let source = data_dir_with(&[(
            "provider-connections.json",
            r#"[{"id":"c1","provider":"openai","api_key":"sk-livevalue","base_url":"https://api.example.com/v1?api_key=querycanary&x=1","enabled":true,"custom":{"username":"usercanary","webhook_secret":"hookcanary","note":"Bearer bearercanary123","tokens":["tokenscanary"],"auth":{"value":"authvaluecanary"},"session_id":"sessioncanary","cookie":"cookiecanary","jwt":"jwtcanary","bearer":"bearervaluecanary","signature":"signaturecanary"}}]"#,
        )]);
        let backup = export(source.path(), true).unwrap();
        let blob = backup
            .files
            .iter()
            .filter_map(|f| f.json.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!blob.contains("bearercanary"), "export full: {blob}");
        let mut doc = serde_json::json!({
            "api_key": 123456789, "token": 987654321,
            "session_window": 3600, "status_code": 200,
            "base_url": "https://hooks.example/services/T12345678/pathcanary9f8e7d6c?x=1",
        });
        redact_credential_shaped(&mut doc);
        let text = doc.to_string();
        for gone in ["123456789", "987654321", "pathcanary9f8e7d6c"] {
            assert!(!text.contains(gone), "backup numeric/url {gone}: {text}");
        }
        for kept in ["3600", "200", "hooks.example"] {
            assert!(text.contains(kept), "kept {kept}: {text}");
        }
    }

    #[test]
    fn block5_backup_crossing_corpus() {
        // Eli BLOCK5 group2, backup side: same names/spellings
        // as the secret-redaction corpus, one predicate/grammar.
        let canary = "Canary9f8e7d6c5b4a3210";
        for name in [
            "logins", "usernames", "salts", "hmacs", "creds", "sid",
            "oauth", "seed", "passkey",
        ] {
            let mut doc = serde_json::json!({ name: canary });
            redact_credential_shaped(&mut doc);
            assert!(!doc.to_string().contains(canary), "structured {name}: {doc}");
            for spelling in [
                format!("{name}={canary}"),
                format!("<{name}>{canary}</{name}>"),
                format!("{name}: &a {canary}"),
                format!("{name}: !!str {canary}"),
                format!("{name} = \"\"\"{canary}\"\"\""),
                format!("{name}[0].value = {canary}"),
            ] {
                let masked = mask_embedded_secrets(&spelling);
                assert!(!masked.contains(canary), "embedded {name}: {spelling:?} -> {masked}");
            }
        }
        for name in ["api%5Fkey", "api%255Fkey", "%70assword"] {
            let mut doc = serde_json::json!({ name: canary });
            redact_credential_shaped(&mut doc);
            assert!(!doc.to_string().contains(canary), "encoded structured {name}: {doc}");
            let masked = mask_embedded_secrets(&format!("{name}={canary}"));
            assert!(!masked.contains(canary), "encoded embedded {name}: {masked}");
        }
        for spelling in [
            format!("Authorization: Token {canary}"),
            format!("Authorization: ApiKey {canary}"),
            "Authorization: Bearer abc123".to_string(),
            "Authorization: Basic dXNlcjpwYXNz".to_string(),
            format!("x: &a {canary}\napi_key: *a"),
            format!("note whsec_{canary} end"),
            format!("-----BEGIN PGP PRIVATE KEY BLOCK-----\n{canary}\n-----END PGP PRIVATE KEY BLOCK-----"),
            format!("-----BEGIN PRIVATE KEY-----\n{canary}\nplease help"),
            format!("tokens[0].access = {canary}"),
            format!("auth[0].value: {canary}"),
        ] {
            let masked = mask_embedded_secrets(&spelling);
            for gone in [canary, "abc123", "dXNlcjpwYXNz"] {
                assert!(!masked.contains(gone), "backup {spelling:?} -> {masked}");
            }
        }
        let mut doc = serde_json::json!({
            "password": {"value": 123456},
            "api_key": {"value": 234567891},
            "tokens": [{"access": 987654321}],
            "seed": 777888999,
            "session_window": 3600,
            "base_url": "https://usercanary123:passcanary456@hooks.example/hook/a1b2c3d4e5",
            "webhook_url": "https://hooks.example/bot123456789:AAEcanary9f8e7d6c5b4a3210/send",
            "note": "Bearer authentication required",
        });
        redact_credential_shaped(&mut doc);
        let text = doc.to_string();
        for gone in [
            "123456", "987654321", "usercanary123", "passcanary456",
            "a1b2c3d4e5", "AAEcanary",
        ] {
            assert!(!text.contains(gone), "backup numeric/url {gone}: {text}");
        }
        for kept in ["777888999", "3600", "authentication required"] {
            assert!(text.contains(kept), "kept {kept}: {text}");
        }
    }

    #[test]
    fn block6_backup_crossing_corpus() {
        // Eli BLOCK6 backup side: same spellings as the
        // redaction corpus through mask_embedded_secrets and
        // structured redact_credential_shaped.
        let canary = "Canary9f8e7d6c5b4a3210";
        for spelling in [
            "Authorization: Token abcdefghij".to_string(),
            "Authorization: ApiKey abcdefghij".to_string(),
            "Authorization: Bearer abcdefghij".to_string(),
            "Authorization: Basic abcdefgh".to_string(),
            "Token abcdefghijklm".to_string(),
            "ApiKey abcdefghijklm".to_string(),
            format!("Authorization: Digest username=\"usercanary123\", response=\"{canary}\""),
            format!("Bearer \"{canary}\""),
            "Bearer \"abcdefghij\"".to_string(),
            format!("X-Api-Key: ApiKey {canary}"),
            format!("run --api-key={canary} now"),
            format!("run --token={canary} now"),
            format!("run --password={canary} now"),
            format!("run --api-key {canary} now"),
            format!("{{\"name\":\"api_key\",\"value\":\"{canary}\"}}"),
            format!("{{\"key\":\"password\",\"value\":\"{canary}\"}}"),
            format!("{{\"value\":\"{canary}\",\"name\":\"api_key\"}}"),
            format!("config[\"api_key\"] = \"{canary}\""),
            format!("config['password'] = '{canary}'"),
            format!("config[\"auth\"].value = {canary}"),
            format!("<api_key><value>{canary}</value></api_key>"),
            format!("users={canary}"),
            format!("sigs={canary}"),
            format!("passes={canary}"),
            format!("keypair={canary}"),
            format!("refresh={canary}"),
            "note whsec_abc12345 end".to_string(),
            format!("api_key: &a.b {canary}"),
            format!("api_key: !!str.foo {canary}"),
            format!("x: &a.b {canary}\napi_key: *a.b"),
            format!("api_key = rb\"\"\"{canary}\"\"\""),
            "xsrf=123456789".to_string(),
            "seed=123456789".to_string(),
            "seed: 123456789".to_string(),
            "user=123456789".to_string(),
            format!("-----BEGIN PRIVATE KEY-----\n{canary} \nsecondline123 \n"),
            format!("-----BEGIN PRIVATE KEY-----\n  {canary}\n\tsecondline123"),
        ] {
            let masked = mask_embedded_secrets(&spelling);
            for gone in [canary, "abcdefgh", "abc12345", "123456789", "secondline123", "usercanary123"] {
                assert!(!masked.contains(gone), "backup {spelling:?} -> {masked}");
            }
        }
        for doc in [
            serde_json::json!({"name":"api_key","value":canary}),
            serde_json::json!({"key":"password","value":canary}),
            serde_json::json!({"env":"API_KEY","value":canary}),
            serde_json::json!({"users":canary}),
            serde_json::json!({"sigs":canary}),
            serde_json::json!({"passes":canary}),
            serde_json::json!({"keypair":canary}),
            serde_json::json!({"refresh":canary}),
            serde_json::json!({"name":"password","value":123456789}),
            serde_json::json!({"note": format!("{{\"name\":\"api_key\",\"value\":\"{canary}\"}}")}),
            serde_json::json!({"base_url":"https://hooks.example/hook/abcdefghijklmnopqrstuv"}),
        ] {
            let mut doc = doc;
            redact_credential_shaped(&mut doc);
            assert!(!doc.to_string().contains(canary)
                && !doc.to_string().contains("123456789")
                && !doc.to_string().contains("abcdefghijklmnopqrstuv"),
                "backup structured -> {doc}");
        }
        // Numeric neighbours and innocuous pairs survive.
        let masked = mask_embedded_secrets("session_window=3600 token_count=123456");
        assert!(masked.contains("3600") && masked.contains("123456"),
            "neighbours masked: {masked}");
        let mut doc = serde_json::json!({"name":"model","value":"gpt-4o-mini","seed":777888999});
        redact_credential_shaped(&mut doc);
        assert!(doc.to_string().contains("gpt-4o-mini")
            && doc.to_string().contains("777888999"), "kept: {doc}");
    }

    #[test]
    fn block7_backup_crossing_corpus() {
        // Eli BLOCK7 backup side: same spellings through
        // mask_embedded_secrets and structured redaction.
        let canary = "Canary9f8e7d6c5b4a3210";
        let mut spellings: Vec<String> = Vec::new();
        for scheme in ["Bearer", "Token", "ApiKey", "Basic", "OAuth", "OAuth2"] {
            for value in ["abcdefgh", "abcdefghij", "abcdefghijkl", "abcdefghijklm"] {
                spellings.push(format!("{scheme} {value}"));
                spellings.push(format!("{scheme} `{value}`"));
            }
        }
        spellings.extend([
            "Digest response=\"abcdefghij\"".to_string(),
            "Digest response=abcdefghij".to_string(),
            format!("name: api_key\nvalue: {canary}"),
            format!("- name: api_key\n  value: {canary}"),
            format!("param: password\nval: {canary}"),
            format!("label: api_key\nvalues:\n  - {canary}"),
            format!("name = \"api_key\"\nvalue = \"{canary}\""),
            format!("type = \"token\"\nvalues = [\"{canary}\"]"),
            format!("name=api_key;value={canary}"),
            format!("value={canary};name=api_key"),
            format!("<api_key value=\"{canary}\"/>"),
            format!("<api_key value=\"{canary}\">"),
            format!("<entry name=\"api_key\" value=\"{canary}\"/>"),
            format!("<input type=\"password\" value=\"{canary}\"/>"),
            format!("<api_key>{canary}"),
            format!("-----BEGIN PRIVATE KEY-----{canary}\nsecondline123"),
            "-----BEGIN PRIVATE KEY-----\nCanary9f 8e7d6c5b\nsecondline123".to_string(),
            "run --api-key -abcdefghij now".to_string(),
            format!("curl -u usercanary123:{canary} https://api.example.com"),
            format!("curl -uusercanary123:{canary} https://api.example.com"),
        ]);
        for name_field in ["param", "property", "type", "id", "label"] {
            for value_field in ["value", "val", "values"] {
                spellings.push(format!(
                    "{{\"{name_field}\":\"api_key\",\"{value_field}\":\"{canary}\"}}"
                ));
            }
        }
        for spelling in &spellings {
            let masked = mask_embedded_secrets(spelling);
            for gone in [canary, "abcdefgh", "Canary9f", "secondline123", "usercanary123"] {
                assert!(!masked.contains(gone), "backup {spelling:?} -> {masked}");
            }
        }
        for name_field in [
            "name", "key", "header", "env", "variable", "field",
            "param", "property", "type", "id", "label",
        ] {
            for value_field in ["value", "val", "values"] {
                for doc in [
                    serde_json::json!({name_field: "api_key", value_field: canary}),
                    serde_json::json!({name_field: "password", value_field: [canary]}),
                ] {
                    let mut doc = doc;
                    redact_credential_shaped(&mut doc);
                    assert!(!doc.to_string().contains(canary),
                        "backup pair {name_field}/{value_field}: {doc}");
                }
            }
        }
        let masked = mask_embedded_secrets("Bearer authentication required");
        assert!(masked.contains("authentication required"), "prose: {masked}");
        let mut doc = serde_json::json!({"type":"string","value":"hello12345"});
        redact_credential_shaped(&mut doc);
        assert!(doc.to_string().contains("hello12345"), "kept: {doc}");
    }

    #[test]
    fn mode_flipped_extras_and_egress_masks_are_treated_as_redacted() {
        // Extras mask under `value`, settings egress masks inside
        // the URL: neither key is credential-shaped, so the old
        // carries-masks check waved a mode-flipped backup through
        // and installed the placeholders as live credentials.
        let extras = backup_with(vec![BackupFile {
            name: "provider-connection-extras.json".into(),
            json: Some(
                r#"{"conn_1":{"headers":[{"name":"x-api-key","value":"acme••••oken"}]}}"#
                    .into(),
            ),
            present: true,
        }]);
        assert!(extras.carries_masked_secrets());
        assert!(validate_backup(&extras, false).is_err());
        assert!(
            extras.omissions().join(" ").contains("mode says \"full\""),
            "{:?}",
            extras.omissions()
        );
        let live_extras =
            r#"{"conn_1":{"headers":[{"name":"x-api-key","value":"live-value"}]}}"#;
        let target = data_dir_with(&[("provider-connection-extras.json", live_extras)]);
        restore(target.path(), &extras, true).unwrap();
        assert_eq!(
            std::fs::read_to_string(
                target.path().join("provider-connection-extras.json")
            )
            .unwrap(),
            live_extras,
            "masked header placeholder must not be installed"
        );

        let settings = backup_with(vec![BackupFile {
            name: "settings.json".into(),
            json: Some(
                r#"{"proxy_defaults":{"egress_proxy_url":"http://****@proxy.internal:8080"}}"#
                    .into(),
            ),
            present: true,
        }]);
        assert!(validate_backup(&settings, false).is_err());
        let target = tempfile::tempdir().unwrap();
        restore(target.path(), &settings, true).unwrap();
        let restored =
            std::fs::read_to_string(target.path().join("settings.json")).unwrap();
        assert!(
            !restored.contains("****@"),
            "placeholder egress installed: {restored}"
        );
    }

    #[test]
    fn history_pending_follows_the_backup_kind() {
        // Complete full, no snapshot: staged deletion, disclosed.
        let source = data_dir_with(&[("combos.json", "[]")]);
        let complete = export(source.path(), false).unwrap();
        assert!(complete.history_change_pending_restart());
        let preview = preview_backup(&complete, false, false).unwrap();
        assert!(
            preview.would_delete.contains(&"history.db".to_string()),
            "{preview:?}"
        );
        let target = tempfile::tempdir().unwrap();
        std::fs::write(
            target.path().join(crate::history::PENDING_RESTORE_FILE),
            b"prior-pending",
        )
        .unwrap();
        let report = restore(target.path(), &complete, false).unwrap();
        assert!(report.history_db_pending_restart);
        assert_eq!(
            std::fs::metadata(
                target.path().join(crate::history::PENDING_RESTORE_FILE)
            )
            .unwrap()
            .len(),
            0,
            "complete full restore stages history deletion, replacing prior pending"
        );

        // Complete redacted: prior pending cleared, live history kept.
        let redacted = export(source.path(), true).unwrap();
        let target = tempfile::tempdir().unwrap();
        std::fs::write(
            target.path().join(crate::history::PENDING_RESTORE_FILE),
            b"prior-pending",
        )
        .unwrap();
        let report = restore(target.path(), &redacted, true).unwrap();
        assert!(!report.history_db_pending_restart);
        assert!(
            !target
                .path()
                .join(crate::history::PENDING_RESTORE_FILE)
                .exists(),
            "redacted restore clears a prior staged history restore"
        );
        assert!(
            report.warnings.iter().any(|w| w.contains("cleared")),
            "{report:?}"
        );

        // Filtered: pending retained, but disclosed in the report.
        let filtered = export_filtered(
            source.path(),
            false,
            Some(&["combos.json".to_string()])
        )
        .unwrap();
        let target = tempfile::tempdir().unwrap();
        std::fs::write(
            target.path().join(crate::history::PENDING_RESTORE_FILE),
            b"prior-pending",
        )
        .unwrap();
        let report = restore(target.path(), &filtered, false).unwrap();
        assert_eq!(
            std::fs::read(
                target.path().join(crate::history::PENDING_RESTORE_FILE)
            )
            .unwrap(),
            b"prior-pending",
            "filtered restore leaves pending history alone"
        );
        assert!(
            report.warnings.iter().any(|w| w.contains("still pending")),
            "{report:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn fifo_pending_restore_refuses_restore_before_any_write() {
        let source = data_dir_with(&[("combos.json", "[]")]);
        let complete = export(source.path(), false).unwrap();
        let target = tempfile::tempdir().unwrap();
        let pending =
            target.path().join(crate::history::PENDING_RESTORE_FILE);
        assert!(std::process::Command::new("mkfifo")
            .arg(&pending)
            .status()
            .unwrap()
            .success());
        let err = restore(target.path(), &complete, false).unwrap_err();
        assert!(err.contains("refusing to restore"), "{err}");
        assert!(
            !target.path().join("combos.json").exists(),
            "refusal happens before any document write"
        );
        assert!(
            std::fs::symlink_metadata(&pending).is_ok(),
            "the FIFO this restore never created is left in place"
        );
    }

    #[cfg(unix)]
    #[test]
    fn session_memo_hardlink_to_never_exported_file_is_refused() {
        // The identity check used to cover only three never-export
        // files; a memo hardlinked to the staged history restore
        // or the operator config passed.
        let source = data_dir_with(&[
            ("history.db.restore-pending", "staged"),
            ("omniroute.toml", "[x]\n"),
        ]);
        for protected in ["history.db.restore-pending", "omniroute.toml"] {
            let alias = format!("warm-{protected}.json");
            std::fs::hard_link(
                source.path().join(protected),
                source.path().join(&alias)
            )
            .unwrap();
            assert!(
                session_document_path(source.path(), Some(&alias)).is_err(),
                "hardlink to {protected} must be refused"
            );
            assert!(
                crate::opencode_free::save_sessions_disk(source.path(), &alias)
                    .is_err(),
                "memo writer must refuse hardlink to {protected}"
            );
        }
        assert!(
            crate::opencode_free::save_sessions_disk(
                source.path(),
                "../settings.json"
            )
            .is_err(),
            "memo writer must refuse escaping the data dir"
        );
    }

    // ── provenance state machine (Eli BLOCK3 item 5) ─────────────

    fn state_file(name: &str, state: DocumentState, present_json: &str) -> Option<BackupFile> {
        match state {
            DocumentState::Missing => None,
            DocumentState::Absent => Some(BackupFile {
                name: name.into(),
                json: None,
                present: false,
            }),
            DocumentState::Present => Some(BackupFile {
                name: name.into(),
                json: Some(present_json.into()),
                present: true,
            }),
        }
    }

    #[test]
    fn provenance_matrix_modes_documents_present_states() {
        // Generated matrix: declared mode x complete x credential
        // state x non-credential state, with a masked carrier
        // document for the mode-flipped variant. Invariants are
        // computed from the inputs, not from the code under test.
        let states = [
            DocumentState::Missing,
            DocumentState::Absent,
            DocumentState::Present,
        ];
        for mode in ["full", "redacted"] {
            for flipped in [false, true] {
                if flipped && mode == "redacted" {
                    continue;
                }
                for complete in [false, true] {
                    for cred_state in states {
                        for doc_state in states {
                            let mut files = Vec::new();
                            if let Some(f) = state_file(
                                "api-keys.json",
                                cred_state,
                                API_KEYS_JSON
                            ) {
                                files.push(f);
                            }
                            if let Some(f) =
                                state_file("quotas.json", doc_state, "[]")
                            {
                                files.push(f);
                            }
                            // Memo recorded absent: redacted_copy
                            // refuses a memo-missing backup (cannot
                            // seed session ids), so the matrix
                            // carries the absent state explicitly.
                            files.push(BackupFile {
                                name: SESSION_DOCUMENT.into(),
                                json: None,
                                present: false,
                            });
                            if flipped {
                                files.push(BackupFile {
                                    name: "combos.json".into(),
                                    json: Some(
                                        r#"[{"id":"c1","name":"x","providers":["p/m"],"description":"sk-****"}]"#
                                            .into(),
                                    ),
                                    present: true,
                                });
                            }
                            let mut backup = backup_with(files);
                            backup.mode = mode.into();
                            backup.complete = complete;
                            let effectively = mode == "redacted" || flipped;
                            let ctx = format!(
                                "mode={mode} flipped={flipped} complete={complete} cred={cred_state:?} doc={doc_state:?}"
                            );
                            assert_eq!(backup.effectively_redacted(), effectively, "{ctx}");
                            assert_eq!(backup.document_state("api-keys.json"), cred_state, "{ctx}");
                            assert_eq!(backup.document_state("quotas.json"), doc_state, "{ctx}");
                            assert_eq!(
                                backup.document_state("settings.json"),
                                DocumentState::Missing,
                                "{ctx}"
                            );

                            let preview =
                                preview_backup(&backup, true, false).unwrap();
                            let write = |n: &str| preview.would_write.iter().any(|w| w == n);
                            let delete = |n: &str| preview.would_delete.iter().any(|w| w == n);
                            // Credential document: redacted (declared
                            // or flipped) never writes or deletes it.
                            assert_eq!(
                                write("api-keys.json"),
                                cred_state == DocumentState::Present && !effectively,
                                "{ctx} {preview:?}"
                            );
                            assert_eq!(
                                delete("api-keys.json"),
                                cred_state == DocumentState::Absent
                                    && complete
                                    && !effectively,
                                "{ctx} {preview:?}"
                            );
                            // Non-credential document follows state.
                            assert_eq!(
                                write("quotas.json"),
                                doc_state == DocumentState::Present,
                                "{ctx} {preview:?}"
                            );
                            assert_eq!(
                                delete("quotas.json"),
                                doc_state == DocumentState::Absent && complete,
                                "{ctx} {preview:?}"
                            );
                            // Missing is never a write or a deletion.
                            assert!(!write("settings.json") && !delete("settings.json"), "{ctx}");
                            assert!(preview.missing_documents.contains(&"settings.json".to_string()), "{ctx}");

                            // redacted_copy preserves every state
                            // exactly and invents no deletions.
                            let copy = backup.redacted_copy().unwrap();
                            assert_eq!(copy.mode, "redacted", "{ctx}");
                            assert_eq!(copy.complete, complete, "{ctx}");
                            assert!(copy.history_db.is_none(), "{ctx}");
                            for tracked in TRACKED {
                                assert_eq!(
                                    copy.document_state(tracked.name),
                                    backup.document_state(tracked.name),
                                    "{ctx} {}",
                                    tracked.name
                                );
                            }
                            if cred_state == DocumentState::Present {
                                let blob = copy.file("api-keys.json").unwrap().json.clone().unwrap();
                                assert!(!blob.contains("or-abcdefghijkl"), "{ctx}: {blob}");
                            }

                            // Selective narrowing keeps provenance:
                            // history selection refused iff
                            // effectively redacted; credential-only
                            // selection stays redacted.
                            let history_sel = vec![HISTORY_DB_DOCUMENT.to_string()];
                            assert_eq!(
                                backup.filtered(&history_sel).is_err(),
                                effectively,
                                "{ctx}"
                            );
                            let cred_sel = vec!["api-keys.json".to_string()];
                            let narrowed = backup.filtered(&cred_sel).unwrap();
                            assert_eq!(narrowed.effectively_redacted(), effectively, "{ctx}");
                            assert_eq!(narrowed.document_state("api-keys.json"), cred_state, "{ctx}");
                            assert_eq!(
                                narrowed.document_state("quotas.json"),
                                DocumentState::Missing,
                                "{ctx}"
                            );
                            let narrowed_preview =
                                preview_backup(&narrowed, true, false).unwrap();
                            if effectively {
                                assert!(
                                    !narrowed_preview.would_write.contains(&"api-keys.json".to_string())
                                        && !narrowed_preview.would_delete.contains(&"api-keys.json".to_string()),
                                    "{ctx} {narrowed_preview:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn inconsistent_provenance_is_refused_never_laundered() {
        for entry in [
            BackupFile {
                name: "api-keys.json".into(),
                json: Some(API_KEYS_JSON.into()),
                present: false,
            },
            BackupFile {
                name: "api-keys.json".into(),
                json: None,
                present: true,
            },
        ] {
            let backup = backup_with(vec![entry]);
            assert!(preview_backup(&backup, true, false).is_err());
            assert!(backup.redacted_copy().is_err());
            assert!(backup.filtered(&["api-keys.json".to_string()]).is_err());
            assert!(backup.filtered(&[HISTORY_DB_DOCUMENT.to_string()]).is_err());
        }
    }

    #[test]
    fn preview_history_action_matrix_discloses_pending_fate() {
        for complete in [false, true] {
            for mode in ["full", "redacted"] {
                for pending in [false, true] {
                    let mut backup = backup_with(vec![BackupFile {
                        name: "combos.json".into(),
                        json: Some("[]".into()),
                        present: true,
                    }]);
                    backup.mode = mode.into();
                    backup.complete = complete;
                    let preview = preview_backup(&backup, true, pending).unwrap();
                    let expected = match (complete, mode) {
                        (true, "full") => "stage_deletion",
                        (true, _) => "clear_pending",
                        (false, _) => "retain_pending",
                    };
                    let ctx = format!("complete={complete} mode={mode} pending={pending}");
                    assert_eq!(preview.history_action, expected, "{ctx}");
                    assert_eq!(preview.pending_history_present, pending, "{ctx}");
                    let warnings = preview.warnings.join(" ");
                    match expected {
                        "stage_deletion" => {
                            assert!(preview.would_delete.contains(&"history.db".to_string()), "{ctx}");
                            assert_eq!(
                                preview.would_delete.contains(&crate::history::PENDING_RESTORE_FILE.to_string()),
                                pending,
                                "{ctx} {preview:?}"
                            );
                        }
                        "clear_pending" => {
                            assert_eq!(
                                preview.would_delete.contains(&crate::history::PENDING_RESTORE_FILE.to_string()),
                                pending,
                                "{ctx} {preview:?}"
                            );
                            assert!(warnings.contains("preserves live history"), "{ctx}: {warnings}");
                        }
                        _ => {
                            assert!(!preview.would_delete.contains(&crate::history::PENDING_RESTORE_FILE.to_string()), "{ctx}");
                            if pending {
                                assert!(warnings.contains("still pending"), "{ctx}: {warnings}");
                            } else {
                                assert!(warnings.contains("no staged history restore is pending"), "{ctx}: {warnings}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn selective_history_from_mode_flipped_backup_is_refused() {
        let mut backup = backup_with(vec![BackupFile {
            name: "combos.json".into(),
            json: Some(r#"[{"id":"c1","name":"x","providers":["p/m"],"description":"sk-****"}]"#.into(),),
            present: true,
        }]);
        backup.history_db = Some(HistoryDbBackup {
            base64: "AAAA".into(),
            bytes: 3,
            history_rows: 0,
            audit_rows: 0,
        });
        assert!(backup.effectively_redacted());
        assert!(backup.filtered(&[HISTORY_DB_DOCUMENT.to_string()]).is_err());
        // And unfiltered preview refuses the carried snapshot too.
        assert!(preview_backup(&backup, true, false).is_err());
    }

    #[test]
    fn snapshot_session_ids_seed_redaction_from_snapshot_documents() {
        // Non-`ses_` warm id this process never held, embedded in
        // another document of the same snapshot.
        let backup = backup_with(vec![
            BackupFile {
                name: "opencode-free-sessions.json".into(),
                json: Some(r#"{"memo":{},"warm":{"opencode-zen":["warmcanary12345"]}}"#.into()),
                present: true,
            },
            BackupFile {
                name: "combos.json".into(),
                json: Some(r#"[{"id":"c1","name":"lane warmcanary12345 was warm","providers":["p/m"]}]"#.into(),),
                present: true,
            },
        ]);
        let copy = backup.redacted_copy().unwrap();
        let blob = copy.files.iter().filter_map(|f| f.json.as_deref()).collect::<Vec<_>>().join("\n");
        assert!(!blob.contains("warmcanary12345"), "{blob}");
        assert!(blob.contains("was warm"), "{blob}");

        // Filtered export that does not select the memo still seeds
        // from the memo on disk.
        let source = data_dir_with(&[
            ("opencode-free-sessions.json", r#"{"memo":{},"warm":{"opencode-zen":["diskcanary12345"]}}"#,),
            ("combos.json", r#"[{"id":"c1","name":"lane diskcanary12345 was warm","providers":["p/m"]}]"#,),
        ]);
        let filtered = export_filtered(source.path(), true, Some(&["combos.json".to_string()])).unwrap();
        let blob = filtered.files.iter().filter_map(|f| f.json.as_deref()).collect::<Vec<_>>().join("\n");
        assert!(!blob.contains("diskcanary12345"), "{blob}");
        assert!(filtered.file("opencode-free-sessions.json").is_none());
    }

    #[test]
    fn known_api_key_values_mask_exact_everywhere_in_redacted_backup() {
        // Pedro simplify call: spelling chase ends, known values
        // are the backstop. A plain-shaped provider/gateway key
        // (no known prefix, no assignment, no scheme) copied bare
        // into a non-credential field of another document must
        // still mask exact in a redacted export/copy — including
        // a filtered export that does not select the key document.
        let provider_key = "plainkeycanary98765";
        let gateway_key = "gatewaykeycanary12345";
        let connections = format!(
            r#"[{{"id":"c1","provider":"acme","api_key":"{provider_key}","enabled":true}}]"#
        );
        let api_keys = format!(r#"[{{"id":"key_1","key":"{gateway_key}"}}]"#);
        let combos = format!(
            r#"[{{"id":"c1","name":"note {provider_key} and {gateway_key} end","providers":["p/m"]}}]"#
        );
        let source = data_dir_with(&[
            ("provider-connections.json", &connections),
            ("api-keys.json", &api_keys),
            ("combos.json", &combos),
        ]);
        for documents in [None, Some(vec!["combos.json".to_string()])] {
            let exported =
                export_filtered(source.path(), true, documents.as_deref()).unwrap();
            let blob = exported
                .files
                .iter()
                .filter_map(|f| f.json.as_deref())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(!blob.contains(provider_key), "{blob}");
            assert!(!blob.contains(gateway_key), "{blob}");
            assert!(blob.contains("note"), "{blob}");
        }
        let backup = backup_with(vec![
            BackupFile {
                name: "opencode-free-sessions.json".into(),
                json: Some(r#"{"memo":{},"warm":{}}"#.into()),
                present: true,
            },
            BackupFile {
                name: "provider-connections.json".into(),
                json: Some(connections),
                present: true,
            },
            BackupFile {
                name: "api-keys.json".into(),
                json: Some(api_keys),
                present: true,
            },
            BackupFile {
                name: "combos.json".into(),
                json: Some(combos.clone()),
                present: true,
            },
        ]);
        let copy = backup.redacted_copy().unwrap();
        let blob = copy
            .files
            .iter()
            .filter_map(|f| f.json.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!blob.contains(provider_key), "{blob}");
        assert!(!blob.contains(gateway_key), "{blob}");
        assert!(blob.contains("note"), "{blob}");
        // Seeding fails closed: a corrupt secret document on disk
        // means its credential values are unknown, so even a
        // filtered redacted export that does not select it
        // refuses instead of seeding fewer values.
        let corrupt = data_dir_with(&[
            ("provider-connections.json", "[{\"api_key\":"),
            ("combos.json", &combos),
        ]);
        assert!(
            export_filtered(
                corrupt.path(),
                true,
                Some(&["combos.json".to_string()])
            )
            .is_err(),
            "corrupt secret document must refuse redacted export"
        );
    }

    #[test]
    fn known_value_masking_prefers_longest_overlapping_value() {
        // Overlapping known values: the longer one masks first
        // even when a shorter one starts earlier, so the tail of
        // the longer secret never rides out verbatim.
        let _guard = KnownCredentialValuesGuard::install(vec![
            "xxcanaryoverlap".to_string(),
            "canaryoverlapyyyy".to_string(),
        ]);
        assert_eq!(
            mask_known_credential_values("xxcanaryoverlapyyyy"),
            "xxca****"
        );
    }

    #[test]
    fn known_value_masking_catches_value_formed_across_mask_boundary() {
        // Masking the longer value forms the shorter star-bearing
        // value across the mask boundary; it must mask too, not
        // ride out because it was absent from the original text.
        let _guard = KnownCredentialValuesGuard::install(vec![
            "zzcanarylongvalue".to_string(),
            "zz****tailcanary".to_string(),
        ]);
        assert_eq!(
            mask_known_credential_values("zzcanarylongvaluetailcanary"),
            "zz****"
        );
    }

    #[test]
    #[ignore = "timing fixture: run manually with --ignored --nocapture"]
    fn known_value_masking_timing_fixture() {
        // Bounded stand-in for the 10k-values x 10MB-text case:
        // 2,000 known values against 1MB of text. The old
        // per-value contains/replace loop scans values x bytes;
        // the automaton scans bytes once.
        let values: Vec<String> = (0..2_000)
            .map(|i| format!("canaryvalue{i:05}secret"))
            .collect();
        let _guard = KnownCredentialValuesGuard::install(values);
        let mut text = "filler text with no secrets here. ".repeat(30_000);
        text.push_str("canaryvalue01999secret");
        let started = std::time::Instant::now();
        let masked = mask_known_credential_values(&text);
        eprintln!(
            "known-value masking: {} bytes, 2000 values, {:?}",
            text.len(),
            started.elapsed()
        );
        assert!(!masked.contains("canaryvalue01999secret"));
    }

    #[test]
    fn exact_value_masker_flood_fails_closed_whole_string() {
        // Crafted overlapping values against a repetitive text
        // would yield unbounded overlapping matches; the masker
        // fails closed to a whole-string mask instead of
        // collecting them (or scanning values x bytes).
        let values: Vec<String> = (6..=300).map(|n| "a".repeat(n)).collect();
        let masker = ExactValueMasker::new(values);
        assert_eq!(masker.mask(&"a".repeat(5_000)), "****");
    }

    #[test]
    fn exact_value_masker_many_values_large_text() {
        // Bounded stand-in for 10k values x 10MB: every planted
        // value masks, surrounding text survives.
        let values: Vec<String> = (0..5_000)
            .map(|i| format!("canaryvalue{i:05}secret"))
            .collect();
        let masker = ExactValueMasker::new(values);
        let mut text = "filler text with no secrets here. ".repeat(6_000);
        text.push_str("canaryvalue00000secret mid canaryvalue04999secret end");
        let masked = masker.mask(&text);
        assert!(!masked.contains("canaryvalue00000secret"), "{masked:.200}");
        assert!(!masked.contains("canaryvalue04999secret"));
        assert!(masked.contains("filler text"));
        assert!(masked.contains(" mid "));
        assert!(masked.ends_with(" end"));
    }

    #[test]
    fn unknown_default_strategy_migrates_like_load() {
        let settings = r#"{"ui":{"locale":"en"},"proxy_defaults":{"default_strategy":"bogus-strategy"}}"#;
        let source = data_dir_with(&[("settings.json", settings)]);
        let backup = export(source.path(), false).unwrap();
        assert!(
            backup.omissions().iter().any(|o| o.contains("bogus-strategy") && o.contains("priority")),
            "{:?}",
            backup.omissions()
        );
        let preview = preview_backup(&backup, false, false).unwrap();
        assert!(preview.warnings.iter().any(|w| w.contains("default_strategy")), "{preview:?}");
        let target = tempfile::tempdir().unwrap();
        restore(target.path(), &backup, false).unwrap();
        let restored: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(target.path().join("settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(restored["proxy_defaults"]["default_strategy"], "priority");
    }

    #[test]
    fn combo_preview_attributes_legacy_auto_and_nested_steps() {
        let combos = r#"[
            {"id":"c1","name":"outer","strategy":"auto","providers":["combo/inner","auto/fast","combo/ghost"]},
            {"id":"c2","name":"inner","strategy":"bogus","providers":["p/m"]}
        ]"#;
        let backup = backup_with(vec![BackupFile {
            name: "combos.json".into(),
            json: Some(combos.into()),
            present: true,
        }]);
        let preview = preview_backup(&backup, false, false).unwrap();
        let warnings = preview.warnings.join("\n");
        assert!(warnings.contains("combo 'outer' strategy \"auto\""), "{warnings}");
        assert!(warnings.contains("combo 'outer' step \"auto/fast\""), "{warnings}");
        assert!(warnings.contains("combo 'outer' nested step \"combo/ghost\""), "{warnings}");
        assert!(warnings.contains("combo 'inner' has unknown strategy \"bogus\""), "{warnings}");
        assert!(!warnings.contains("combo/inner\" names"), "{warnings}");
    }

    #[cfg(unix)]
    #[test]
    fn default_session_memo_symlink_or_hardlink_alias_refused() {
        let source = data_dir_with(&[("settings.json", "{}")]);
        std::os::unix::fs::symlink(
            source.path().join("settings.json"),
            source.path().join("opencode-free-sessions.json"),
        )
        .unwrap();
        assert!(session_document_path(source.path(), None).is_err());
        assert!(session_document_path(source.path(), Some("opencode-free-sessions.json")).is_err());
        assert!(export(source.path(), false).is_err());

        let source = data_dir_with(&[("history.db", "db")]);
        std::fs::hard_link(
            source.path().join("history.db"),
            source.path().join("opencode-free-sessions.json"),
        )
        .unwrap();
        assert!(session_document_path(source.path(), None).is_err());

        // A plain default memo still resolves.
        let source = data_dir_with(&[("opencode-free-sessions.json", r#"{"memo":{},"warm":{}}"#)]);
        assert!(session_document_path(source.path(), None).is_ok());
    }

    #[test]
    fn block4_redacted_complete_requires_allow_redacted_matrix() {
        // B1: declared-redacted and mode-flipped backups, complete
        // or filtered, secret document present/absent/missing. A
        // complete redacted restore deletes absent documents and
        // clears a pending history restore, so it needs
        // allow_redacted even when no secret document is present to
        // trip the old present-only gate. A filtered restore of
        // only non-secret documents stays allowed without the flag.
        let states = [
            DocumentState::Missing,
            DocumentState::Absent,
            DocumentState::Present,
        ];
        for flipped in [false, true] {
            for complete in [false, true] {
                for secret_state in states {
                    let mut files = Vec::new();
                    if let Some(f) = state_file("settings.json", secret_state, "{}") {
                        files.push(f);
                    }
                    files.push(BackupFile {
                        name: "combos.json".into(),
                        json: Some(if flipped {
                            r#"[{"id":"c1","name":"x","providers":["p/m"],"description":"sk-****"}]"#
                        } else {
                            "[]"
                        }
                        .into()),
                        present: true,
                    });
                    let mut backup = backup_with(files);
                    backup.mode = if flipped { "full" } else { "redacted" }.into();
                    backup.complete = complete;
                    assert!(backup.effectively_redacted());
                    let ctx = format!(
                        "flipped={flipped} complete={complete} secret={secret_state:?}"
                    );
                    let needs_flag =
                        complete || secret_state == DocumentState::Present;
                    assert_eq!(
                        preview_backup(&backup, false, true).is_err(),
                        needs_flag,
                        "{ctx}: preview without allow_redacted"
                    );
                    assert!(
                        preview_backup(&backup, true, true).is_ok(),
                        "{ctx}: preview with allow_redacted"
                    );
                    // The real restore: refused cases must not delete
                    // the absent secret document nor clear the
                    // pending history restore.
                    let target = data_dir_with(&[
                        ("settings.json", "{}"),
                        (crate::history::PENDING_RESTORE_FILE, "pending"),
                    ]);
                    let result = restore(target.path(), &backup, false);
                    assert_eq!(result.is_err(), needs_flag, "{ctx}: restore");
                    if needs_flag {
                        assert!(
                            target.path().join("settings.json").exists(),
                            "{ctx}: refused restore deleted settings.json"
                        );
                        assert!(
                            target
                                .path()
                                .join(crate::history::PENDING_RESTORE_FILE)
                                .exists(),
                            "{ctx}: refused restore cleared pending history"
                        );
                    }
                }
            }
        }
        // With the flag, the complete redacted restore does delete
        // the absent (non-credential) secret document and clear the
        // pending history restore, and the report names both.
        let mut backup = backup_with(vec![
            BackupFile {
                name: "settings.json".into(),
                json: None,
                present: false,
            },
            BackupFile {
                name: "combos.json".into(),
                json: Some("[]".into()),
                present: true,
            },
        ]);
        backup.mode = "redacted".into();
        backup.complete = true;
        let target = data_dir_with(&[
            ("settings.json", "{}"),
            (crate::history::PENDING_RESTORE_FILE, "pending"),
        ]);
        let report = restore(target.path(), &backup, true).unwrap();
        assert!(!target.path().join("settings.json").exists());
        assert!(!target
            .path()
            .join(crate::history::PENDING_RESTORE_FILE)
            .exists());
        assert!(report.deleted_absent.contains(&"settings.json".to_string()));
        assert!(report
            .would_delete
            .contains(&"settings.json".to_string()), "{report:?}");
        assert!(report
            .would_delete
            .contains(&crate::history::PENDING_RESTORE_FILE.to_string()), "{report:?}");
        assert!(report.effectively_redacted && report.complete);
        assert_eq!(report.declared_mode, "redacted");
        assert!(!report.omissions.is_empty());
    }

    #[test]
    fn block4_owner_validators_gate_quota_limits_and_secret_redaction() {
        // B3: parse-only validation let owner-invalid documents
        // restore and then fail (or silently salvage) at load.
        let quota_cases: &[(&str, bool)] = &[
            (r#"{"providerDefaults":{},"accounts":{},"queueWaitMs":5000}"#, true),
            // Duplicate pool id.
            (r#"{"pools":[{"id":"p1","members":[{"connectionId":"a"}]},{"id":"p1","members":[{"connectionId":"b"}]}]}"#, false),
            // Pool with no members.
            (r#"{"pools":[{"id":"p1","members":[]}]}"#, false),
            // Bad pool id shape.
            (r#"{"pools":[{"id":"bad id!","members":[{"connectionId":"a"}]}]}"#, false),
            // Anchor out of range.
            (r#"{"accounts":{"a":{"rpm":5,"windows":{"rpm":{"fixed":{"anchorMinute":2000}}}}}}"#, false),
            // Converted unit with a budget but no rate.
            (r#"{"accounts":{"a":{"tpm":5,"unit":"usd"}}}"#, false),
            // Non-positive conversion rate.
            (r#"{"accounts":{"a":{"tpm":5,"unit":"usd","unitsPer1kTokens":-1}}}"#, false),
        ];
        for (text, valid) in quota_cases {
            let backup = backup_with(vec![BackupFile {
                name: "quota-limits.json".into(),
                json: Some((*text).into()),
                present: true,
            }]);
            assert_eq!(
                preview_backup(&backup, false, false).is_ok(),
                *valid,
                "quota-limits {text}"
            );
        }
        let redaction_cases: &[(&str, bool)] = &[
            (r#"{"enabled":true,"mode":"vault","storage":"ram","vault_ttl_hours":24,"label_style":"generic"}"#, true),
            (r#"{"mode":"bogus"}"#, false),
            (r#"{"storage":"bogus"}"#, false),
            (r#"{"vault_ttl_hours":0}"#, false),
            (r#"{"vault_ttl_hours":721}"#, false),
            (r#"{"label_style":"bogus"}"#, false),
            (r#"{"overrides":{"key_1":{"mode":"bogus"}}}"#, false),
            (r#"{"overrides":{"":{"mode":"vault"}}}"#, false),
        ];
        for (text, valid) in redaction_cases {
            let backup = backup_with(vec![BackupFile {
                name: "secret-redaction.json".into(),
                json: Some((*text).into()),
                present: true,
            }]);
            assert_eq!(
                preview_backup(&backup, false, false).is_ok(),
                *valid,
                "secret-redaction {text}"
            );
        }
    }

    #[test]
    fn block4_misshapen_memo_seeding_fails_closed() {
        // B4: every misshapen known memo shape must refuse a
        // filtered redacted export (memo not selected) and a
        // redacted copy, instead of seeding fewer ids and letting
        // an embedded warm id ride out in another document.
        let misshapen = [
            r#"{"memo":"nope"}"#,
            r#"{"memo":null}"#,
            r#"{"memo":{"seed":{"session":42}}}"#,
            r#"{"memo":{"seed":{}}}"#,
            r#"{"memo":{"seed":"nope"}}"#,
            r#"{"warm":"nope"}"#,
            r#"{"warm":{"lane":"warmcanary12345"}}"#,
            r#"{"warm":{"lane":[42]}}"#,
            r#"{"warm_refusals":"nope"}"#,
            r#"{"warm_refusals":{"lane":["warmcanary12345"]}}"#,
            r#"{"warm_refusals":{"lane":{"warmcanary12345":"many"}}}"#,
        ];
        for memo in misshapen {
            assert!(extract_session_ids(memo).is_err(), "extract {memo}");
            let source = data_dir_with(&[
                ("opencode-free-sessions.json", memo),
                (
                    "combos.json",
                    r#"[{"id":"c1","name":"lane warmcanary12345 was warm","providers":["p/m"]}]"#,
                ),
            ]);
            assert!(
                export_filtered(source.path(), true, Some(&["combos.json".to_string()]))
                    .is_err(),
                "filtered redacted export with memo {memo}"
            );
            let backup = backup_with(vec![
                BackupFile {
                    name: "opencode-free-sessions.json".into(),
                    json: Some(memo.into()),
                    present: true,
                },
                BackupFile {
                    name: "combos.json".into(),
                    json: Some("[]".into()),
                    present: true,
                },
            ]);
            assert!(backup.redacted_copy().is_err(), "redacted copy {memo}");
        }
        // Well-shaped memo still seeds and exports.
        let source = data_dir_with(&[
            (
                "opencode-free-sessions.json",
                r#"{"memo":{"seedhash":{"session":"warmcanary12345","used_at_ms":1}},"warm":{"lane":["warmcanary12345"]},"warm_refusals":{"lane":{"warmcanary12345":2}}}"#,
            ),
            (
                "combos.json",
                r#"[{"id":"c1","name":"lane warmcanary12345 was warm","providers":["p/m"]}]"#,
            ),
        ]);
        let filtered =
            export_filtered(source.path(), true, Some(&["combos.json".to_string()])).unwrap();
        let blob = filtered
            .files
            .iter()
            .filter_map(|f| f.json.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!blob.contains("warmcanary12345"), "{blob}");
    }

    #[test]
    fn block5_quotas_document_owner_validation_matrix() {
        // Parse-only validation let owner-rejected rows restore
        // and then degrade on reload/boot salvage. Every owner
        // rule (try_upsert + boot salvage) is a preview refusal.
        let long_label = "x".repeat(201);
        let cases: Vec<(String, bool)> = vec![
            (r#"[]"#.into(), true),
            (r#"[{"provider":"acme","cutoff":10,"rpm":60,"concurrent":2,"balance":1.5,"label":"main","tier":"paid","currency":"USD"}]"#.into(), true),
            // Boundary values the owner accepts.
            (r#"[{"provider":"acme","cutoff":0},{"provider":"beta","cutoff":100000,"rpm":100000,"concurrent":10000}]"#.into(), true),
            (r#"[{"provider":""}]"#.into(), false),
            (r#"[{"provider":"  "}]"#.into(), false),
            (r#"[{"provider":"acme"},{"provider":"acme"}]"#.into(), false),
            (r#"[{"provider":"acme","cutoff":-1}]"#.into(), false),
            (r#"[{"provider":"acme","cutoff":100001}]"#.into(), false),
            (r#"[{"provider":"acme","cutoff":1e999}]"#.into(), false),
            (r#"[{"provider":"acme","rpm":100001}]"#.into(), false),
            (r#"[{"provider":"acme","concurrent":10001}]"#.into(), false),
            (r#"[{"provider":"acme","balance":1e999}]"#.into(), false),
            (format!(r#"[{{"provider":"acme","label":"{long_label}"}}]"#), false),
            (r#"[{"provider":"acme","note":"bad\u0001note"}]"#.into(), false),
            (r#"[{"provider":"acme","currency":"12345678901234567"}]"#.into(), false),
            (r#"[{"provider":"acme","tier":"12345678901234567890123456789012345678901234567890123456789012345"}]"#.into(), false),
        ];
        for (text, valid) in &cases {
            let backup = backup_with(vec![BackupFile {
                name: "quotas.json".into(),
                json: Some(text.clone()),
                present: true,
            }]);
            assert_eq!(
                preview_backup(&backup, false, false).is_ok(),
                *valid,
                "quotas {text}"
            );
        }
    }

    #[test]
    fn block5_redacted_copy_memo_state_matrix() {
        // Memo missing = session ids unknown here: refuse rather
        // than seed empty and let an embedded non-`ses_` id ride
        // out. Memo absent = recorded none: copy proceeds. Memo
        // present: seeds and masks the embedded id.
        let combos = BackupFile {
            name: "combos.json".into(),
            json: Some(
                r#"[{"id":"c1","name":"lane warmcanary12345 was warm","providers":["p/m"]}]"#
                    .into(),
            ),
            present: true,
        };
        let missing = backup_with(vec![combos.clone()]);
        let err = missing.redacted_copy().unwrap_err();
        assert!(err.contains(SESSION_DOCUMENT), "{err}");

        let absent = backup_with(vec![
            combos.clone(),
            BackupFile {
                name: SESSION_DOCUMENT.into(),
                json: None,
                present: false,
            },
        ]);
        let copy = absent.redacted_copy().unwrap();
        assert_eq!(
            copy.document_state(SESSION_DOCUMENT),
            DocumentState::Absent
        );

        let present = backup_with(vec![
            combos,
            BackupFile {
                name: SESSION_DOCUMENT.into(),
                json: Some(
                    r#"{"memo":{},"warm":{"opencode-zen":["warmcanary12345"]}}"#.into(),
                ),
                present: true,
            },
        ]);
        let copy = present.redacted_copy().unwrap();
        let blob = copy
            .files
            .iter()
            .filter_map(|f| f.json.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!blob.contains("warmcanary12345"), "{blob}");
    }

    #[test]
    fn block5_auth_absent_complete_restore_warns_changeme_fallback() {
        let mut backup = backup_with(vec![BackupFile {
            name: "dashboard-auth.json".into(),
            json: None,
            present: false,
        }]);
        backup.complete = true;
        let preview = preview_backup(&backup, false, false).unwrap();
        assert!(
            preview.would_delete.contains(&"dashboard-auth.json".to_string()),
            "{preview:?}"
        );
        assert!(
            preview
                .warnings
                .iter()
                .any(|w| w.contains("dashboard-auth.json") && w.contains("CHANGEME")),
            "{preview:?}"
        );
    }

    #[test]
    fn block4_filtered_unknown_mode_and_summary_provenance() {
        // B6/B5: selective narrowing must not launder an unknown
        // mode (or future format) into a servable backup, and the
        // summary names declared vs effective plus the full
        // secret-document set the dashboard used to hardcode.
        for (mode, version) in [("banana", FORMAT_VERSION), ("full", FORMAT_VERSION + 1), ("redacted", 0)] {
            let mut backup = backup_with(vec![BackupFile {
                name: "combos.json".into(),
                json: Some("[]".into()),
                present: true,
            }]);
            backup.mode = mode.into();
            backup.format_version = version;
            assert!(
                backup.filtered(&["combos.json".to_string()]).is_err(),
                "filtered mode={mode} version={version}"
            );
            assert!(backup.check_provenance().is_err(), "provenance {mode} {version}");
        }
        let mut backup = backup_with(vec![BackupFile {
            name: "combos.json".into(),
            json: Some(
                r#"[{"id":"c1","name":"x","providers":["p/m"],"description":"sk-****"}]"#.into(),
            ),
            present: true,
        }]);
        backup.complete = true;
        let summary = backup.summary();
        assert_eq!(summary.declared_mode, "full");
        assert_eq!(summary.mode, "full");
        assert!(summary.effectively_redacted);
        assert!(summary.complete);
        for secret in [
            "settings.json",
            "secret-redaction.json",
            "custom-system-prompt.txt",
            "provider-credentials.json",
            "quota-usage.json",
            "selection-affinity.json",
            "opencode-free-sessions.json",
            "discovered-providers.json",
            "upstream-quota-anchors.json",
        ] {
            assert!(
                summary.secret_documents.iter().any(|n| n == secret),
                "secret_documents missing {secret}: {:?}",
                summary.secret_documents
            );
            let row = summary
                .documents
                .iter()
                .find(|d| d.name == secret)
                .unwrap();
            assert!(row.secret, "{secret} row secret flag");
        }
        assert!(summary
            .credential_documents
            .iter()
            .any(|n| n == "api-keys.json"));
        // Filename names filtered vs complete (this backup is
        // effectively redacted, so no -full marker either way).
        assert!(
            !suggested_filename(&backup).contains("filtered"),
            "{}",
            suggested_filename(&backup)
        );
        backup.complete = false;
        assert!(
            suggested_filename(&backup).ends_with("-filtered.json"),
            "{}",
            suggested_filename(&backup)
        );
    }
}
