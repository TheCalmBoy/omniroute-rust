//! Persistent, editable gateway settings store.
//!
//! Backend choice: a **JSON file** at `$DATA_DIR/settings.json`, written with
//! [`crate::write_secret_file`] (temp file + `rename`, mode 0600). This is the
//! same persistence model as `provider-connections.json`, `combos.json`,
//! `quotas.json` and `api-keys.json` in this fork.
//!
//! Why JSON-on-disk and not a database: this crate has **no `sqlx` and no
//! `sqlite`** dependency and `Cargo.toml` is off-limits for this task, so a
//! SQL backend is not an option here. Every other piece of durable state in the
//! gateway already lives in a small JSON document under `$DATA_DIR`, so a JSON
//! document keeps the subsystem consistent with its neighbours, needs no new
//! dependencies, and is trivially hand-editable / inspectable. The whole
//! document is small (a few hundred bytes), so read-modify-write on each edit is
//! cheap and — because we re-read from disk on every access — there is no
//! in-memory copy that can drift from what is persisted.
//!
//! Atomicity: [`crate::write_secret_file`] writes a temporary file and renames
//! it over the target, so a crash mid-write can never leave a truncated
//! `settings.json` behind. That is what makes settings survive a restart.

use super::settings::Settings;
use std::path::{Path, PathBuf};

/// File name of the persisted settings document, resolved under `$DATA_DIR`.
pub const SETTINGS_FILE: &str = "settings.json";

/// Loads and stores the editable settings document.
///
/// Deliberately stateless: each call reads the file from disk. A dashboard edit
/// is rare, so the disk hit is irrelevant, and a stateless store can never
/// disagree with the file — which is exactly the "survives a restart" property
/// we are after.
pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(SETTINGS_FILE),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load the persisted settings, falling back to `Settings::default()` when
    /// the file is missing or unreadable. A corrupt document degrades to
    /// defaults rather than poisoning every request; the next successful write
    /// repairs it.
    pub fn load(&self) -> Settings {
        let mut settings: Settings = std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        // A stored unknown strategy must not break boot (or poison every
        // later PATCH through validation): warn and fall back in memory.
        // The file is left untouched; the next successful write repairs it.
        if !crate::router::combo::is_known_strategy(&settings.proxy_defaults.default_strategy) {
            tracing::warn!(
                strategy = %settings.proxy_defaults.default_strategy,
                "stored default_strategy is unknown; falling back to priority"
            );
            settings.proxy_defaults.default_strategy = "priority".into();
        }
        settings
    }

    /// Atomically persist `settings`. Returns the path written.
    pub fn save(&self, settings: &Settings) -> Result<PathBuf, String> {
        let errors = Settings::validate(settings);
        if !errors.is_empty() {
            return Err(errors.join("; "));
        }
        let payload = serde_json::to_string_pretty(settings)
            .map_err(|e| format!("serialize settings failed: {e}"))?;
        crate::write_secret_file(&self.path, &payload)
            .map_err(|e| format!("write settings failed: {e}"))?;
        Ok(self.path.clone())
    }

    /// Read-modify-write: apply `f` to the currently persisted document,
    /// validate, and persist. This is the primitive behind `PATCH`.
    pub fn update<F>(&self, f: F) -> Result<Settings, String>
    where
        F: FnOnce(&mut Settings),
    {
        let mut settings = self.load();
        f(&mut settings);
        settings.updated_at_ms = crate::server::security::now_ms();
        self.save(&settings)?;
        Ok(settings)
    }

    /// Replace the whole document with `settings` (the `POST` semantics).
    /// Missing groups come from `Settings::default()` because `settings` is a
    /// complete document by construction.
    pub fn replace(&self, mut settings: Settings) -> Result<Settings, String> {
        settings.updated_at_ms = crate::server::security::now_ms();
        self.save(&settings)?;
        Ok(settings)
    }
}

/// Mask a secret-bearing string for echo back to a client.
///
/// Never returns the input unchanged unless there is nothing sensitive in it.
/// Empty/None → None; short values are fully elided; longer values keep a
/// two-character prefix so an operator can tell which credential is which.
pub fn mask_secret(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    if value.is_empty() {
        return None;
    }
    if value.len() <= 4 {
        return Some("****".to_string());
    }
    let prefix: String = value.chars().take(2).collect();
    Some(format!("{prefix}****"))
}

/// Mask the userinfo password of a proxy URL (`http://user:pass@host`), keeping
/// scheme + host so the value stays recognisable without leaking the password.
/// A URL without embedded credentials is returned verbatim.
pub fn mask_proxy_url(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    if value.is_empty() {
        return None;
    }
    // Split `<scheme>://<userinfo@><host>` without pulling in a URL crate.
    let (scheme, rest) = match value.split_once("://") {
        Some((scheme, rest)) => (scheme, rest),
        None => return mask_secret(Some(value)),
    };
    // The userinfo ends at the *last* `@` in the authority: a password may
    // itself contain `@` (`user:p@ss@host`), and splitting at the first one
    // would leave the tail of the password standing where the host belongs.
    // An `@` in the path is not userinfo, so only the authority is searched.
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, Some(path)),
        None => (rest, None),
    };
    match authority.rsplit_once('@') {
        Some((userinfo, host)) => {
            let masked_userinfo = match userinfo.split_once(':') {
                Some((user, _pass)) => format!("{user}:****"),
                None => "****".to_string(),
            };
            let suffix = path.map(|p| format!("/{p}")).unwrap_or_default();
            Some(format!("{scheme}://{masked_userinfo}@{host}{suffix}"))
        }
        None => Some(value.to_string()),
    }
}

/// A client-safe view of a settings document: every secret-bearing field is
/// masked. This is the *only* shape a GET/PATCH/POST response ever serialises,
/// so a stored secret can never be echoed back verbatim.
pub fn redacted(settings: &Settings) -> Settings {
    let mut out = settings.clone();
    out.proxy_defaults.egress_proxy_url = mask_proxy_url(
        settings.proxy_defaults.egress_proxy_url.as_deref(),
    );
    out
}

#[cfg(test)]
mod store_tests {
    use super::*;
    use crate::server::settings::{self, ProviderDefaults, ProxyDefaults};

    #[test]
    fn settings_round_trip_and_survive_a_reload_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(dir.path());

        let written = store
            .update(|s| {
                s.provider_defaults.request_timeout_ms = 123_456;
                s.proxy_defaults.default_strategy = "round-robin".into();
            })
            .unwrap();

        assert_eq!(written.provider_defaults.request_timeout_ms, 123_456);

        // A brand-new store (the "restart") must read the same values back.
        let reloaded = SettingsStore::new(dir.path()).load();
        assert_eq!(reloaded.provider_defaults.request_timeout_ms, 123_456);
        assert_eq!(reloaded.proxy_defaults.default_strategy, "round-robin");
    }

    #[test]
    fn replace_persists_every_group_and_survives_reload() {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(dir.path());

        let mut doc = Settings::default();
        doc.compression_defaults.enabled = true;
        doc.compression_defaults.default_mode = "lite".into();
        doc.prompt_cache.strip_historical_reasoning = true;
        doc.log_retention.max_age_days = 30;
        doc.ui.log_page_size = 100;
        store.replace(doc).unwrap();

        let reloaded = SettingsStore::new(dir.path()).load();
        assert!(reloaded.compression_defaults.enabled);
        assert_eq!(reloaded.compression_defaults.default_mode, "lite");
        assert!(reloaded.prompt_cache.strip_historical_reasoning);
        assert_eq!(reloaded.log_retention.max_age_days, 30);
        assert_eq!(reloaded.ui.log_page_size, 100);
    }

    #[test]
    fn invalid_document_is_rejected_and_not_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(dir.path());

        let mut doc = Settings::default();
        doc.provider_defaults.connect_timeout_ms = 0; // below the floor
        let err = store.save(&doc).unwrap_err();
        assert!(err.contains("connect_timeout_ms"), "unexpected error: {err}");
        // Nothing was written: a later load still yields pristine defaults.
        assert_eq!(
            store.load().provider_defaults.connect_timeout_ms,
            ProviderDefaults::default().connect_timeout_ms
        );
    }

    #[test]
    fn a_file_written_before_a_field_existed_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE);
        std::fs::write(
            &path,
            r#"{"provider_defaults":{"request_timeout_ms":42}}"#,
        )
        .unwrap();

        let reloaded = SettingsStore::new(dir.path()).load();
        assert_eq!(reloaded.provider_defaults.request_timeout_ms, 42);
        // Every other group fell back to its default, not to garbage.
        assert_eq!(
            reloaded.proxy_defaults,
            ProxyDefaults::default()
        );
    }

    #[test]
    fn missing_file_yields_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(SettingsStore::new(dir.path()).load(), Settings::default());
    }

    #[test]
    fn settings_file_is_not_group_or_world_readable() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let store = SettingsStore::new(dir.path());
            store
                .update(|s| s.provider_defaults.request_timeout_ms = 9_000)
                .unwrap();
            let mode = std::fs::metadata(dir.path().join(SETTINGS_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "settings must be 0600 (mode {mode:o})");
        }
    }

    #[test]
    fn secrets_are_masked_on_read() {
        assert_eq!(
            mask_proxy_url(Some("http://user:s3cr3t@proxy.internal:8080")),
            Some("http://user:****@proxy.internal:8080".to_string())
        );
        // No credentials embedded → returned verbatim (nothing to leak).
        assert_eq!(
            mask_proxy_url(Some("socks5://proxy.internal:1080")),
            Some("socks5://proxy.internal:1080".to_string())
        );
        // A password containing `@` is masked whole: splitting at the first
        // `@` would leak its tail as if it were the host.
        assert_eq!(
            mask_proxy_url(Some("http://user:p@ss-canary@proxy.internal:8080")),
            Some("http://user:****@proxy.internal:8080".to_string())
        );
        // An `@` in the path is not userinfo and does not trigger masking.
        assert_eq!(
            mask_proxy_url(Some("http://proxy.internal:8080/path@x")),
            Some("http://proxy.internal:8080/path@x".to_string())
        );
        // Bare secret → elided.
        assert_eq!(mask_secret(Some("sk-abcdef")), Some("sk****".to_string()));
        assert_eq!(mask_secret(Some("")), None);
        assert_eq!(mask_secret(None), None);

        // The redacted view is what a client sees; the stored value is intact.
        let mut doc = Settings::default();
        doc.proxy_defaults.egress_proxy_url =
            Some("http://user:s3cr3t@proxy.internal:8080".into());
        let view = redacted(&doc);
        assert_eq!(
            view.proxy_defaults.egress_proxy_url.as_deref(),
            Some("http://user:****@proxy.internal:8080")
        );
        assert_eq!(
            doc.proxy_defaults.egress_proxy_url.as_deref(),
            Some("http://user:s3cr3t@proxy.internal:8080")
        );
    }

    #[test]
    fn schema_validates_and_rejects_bad_input() {
        let mut doc = Settings::default();
        assert!(settings::validate(&doc).is_empty());

        doc.proxy_defaults.default_strategy = "not-a-strategy".into();
        assert!(settings::validate(&doc)
            .iter()
            .any(|e| e.contains("default_strategy")));

        let mut doc = Settings::default();
        doc.provider_defaults.request_timeout_ms = 1; // below floor
        assert!(settings::validate(&doc)
            .iter()
            .any(|e| e.contains("request_timeout_ms")));

        let mut doc = Settings::default();
        doc.ui.locale = "fr".into();
        assert!(settings::validate(&doc)
            .iter()
            .any(|e| e.contains("locale")));

        let mut doc = Settings::default();
        doc.log_retention.max_entries = 10; // below floor
        assert!(settings::validate(&doc)
            .iter()
            .any(|e| e.contains("max_entries")));
    }
}