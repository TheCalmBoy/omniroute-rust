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

use super::settings::{
    normalize_nav_ids, normalize_preset_names, normalize_stored_cache_groups,
    rename_stored_builtin_presets, Settings,
};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Serialises settings read-modify-write cycles (PATCH/POST handlers).
///
/// The store is stateless and re-reads the file on every access, so two
/// concurrent PATCHes would otherwise both merge onto the same base document
/// and the second write would silently drop the first edit. One process-wide
/// lock is enough: edits are rare, and different data dirs (tests) merely
/// serialise against each other.
pub async fn write_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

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
    /// the file is missing or unreadable.
    ///
    /// A *corrupt* document (present but unparseable) is quarantined —
    /// renamed aside to `settings.json.corrupt-<ms>` and logged at error
    /// level — instead of being silently treated as defaults: the next
    /// successful write would otherwise overwrite the only copy of whatever
    /// the operator had configured, with no trace of why it vanished.
    pub fn load(&self) -> Settings {
        let mut settings: Settings = match crate::read_regular_file_to_string(&self.path) {
            Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(value) if value.is_object() => match serde_json::from_value(value) {
                    Ok(settings) => settings,
                    Err(e) => {
                        self.quarantine_corrupt(&e);
                        Settings::default()
                    }
                },
                Ok(_) => {
                    let e = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(
                        &text,
                    )
                    .unwrap_err();
                    self.quarantine_corrupt(&e);
                    Settings::default()
                }
                Err(e) => {
                    self.quarantine_corrupt(&e);
                    Settings::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => {
                tracing::warn!(
                    path = %self.path.display(),
                    error = %e,
                    "settings file could not be read; using defaults"
                );
                Settings::default()
            }
        };
        // The sticky session window duplicated the affinity pin lifetime
        // and is no longer shown in Settings. Fold a stored live value
        // into the affinity lifetime so the visible setting is the one
        // in force; the next write persists the cleared window.
        if settings.group_live("proxy_defaults")
            && settings.proxy_defaults.sticky_session_window_seconds > 0
        {
            settings.selection.affinity_ttl_seconds =
                settings.proxy_defaults.sticky_session_window_seconds;
            settings.proxy_defaults.sticky_session_window_seconds = 0;
        }
        if settings.schema_version > 1 {
            tracing::warn!(
                schema_version = settings.schema_version,
                "settings.json schema is newer than this build understands; saves are refused so future fields are not dropped"
            );
        }
        // English-only migration: a stored zh (or en-*) preference
        // becomes en silently once; the next write persists it. Any
        // other stored value is unsupported and also falls back, but
        // loudly, since it was never a shipped locale.
        let locale = settings.ui.locale.to_ascii_lowercase();
        if locale.starts_with("zh") || locale.starts_with("en") || locale.is_empty() {
            settings.ui.locale = "en".into();
        } else {
            tracing::warn!(locale = %settings.ui.locale, "stored ui.locale is unsupported; falling back to en");
            settings.ui.locale = "en".into();
        }
        // Stored blank clearable optionals (hand edit / older build
        // persisting Some("")) read as cleared, values trimmed;
        // the next write persists the normalized form.
        for field in [
            &mut settings.proxy_defaults.egress_proxy_url,
            &mut settings.ui.default_combo,
        ] {
            *field = field
                .take()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty());
        }
        settings.ui.hidden_nav = normalize_nav_ids(&settings.ui.hidden_nav);
        settings.ui.shell_pins = normalize_nav_ids(&settings.ui.shell_pins);
        normalize_preset_names(&mut settings.ui.compression_presets);
        // A custom preset named like a built-in predates the
        // validation block (API-created; the dashboard always
        // refused): rename in memory, settings preserved, so it
        // cannot poison every later save. The next write persists
        // the renamed form, like the locale/strategy migrations.
        let mut preset_names: Vec<&mut String> = settings
            .ui
            .compression_presets
            .iter_mut()
            .map(|preset| &mut preset.name)
            .collect();
        for (old, new) in rename_stored_builtin_presets(&mut preset_names) {
            tracing::warn!(
                old = %old,
                new = %new,
                "stored custom compression preset reuses a built-in preset name; renaming it"
            );
        }
        settings.selection.cache_groups =
            normalize_stored_cache_groups(&settings.selection.cache_groups);
        // Hand-edited invalid values: surface them at load instead of
        // applying raw and then failing every later save.
        let errors = Settings::validate(&settings);
        if !errors.is_empty() {
            tracing::warn!(errors = %errors.join("; "), "stored settings fail validation; fix settings.json or save from the dashboard");
        }
        // A stored unknown strategy must not break boot (or poison every
        // later PATCH through validation): warn and fall back in memory.
        // The file is left untouched; the next successful write repairs it.
        if let Some(canonical) =
            crate::router::combo::legacy_strategy_migration(&settings.proxy_defaults.default_strategy)
        {
            tracing::warn!(
                strategy = %settings.proxy_defaults.default_strategy,
                canonical,
                "stored default_strategy is a collapsed legacy name; migrating in memory"
            );
            settings.proxy_defaults.default_strategy = canonical.into();
        }
        if !crate::router::combo::is_known_strategy(&settings.proxy_defaults.default_strategy) {
            tracing::warn!(
                strategy = %settings.proxy_defaults.default_strategy,
                "stored default_strategy is unknown; falling back to priority"
            );
            settings.proxy_defaults.default_strategy = "priority".into();
        }
        settings
    }

    /// Move an unparseable settings file aside so a later write cannot
    /// destroy it. Best effort: if the rename fails the file stays put and
    /// the failure is logged, rather than failing every settings read.
    fn quarantine_corrupt(&self, parse_error: &serde_json::Error) {
        if crate::read_only_mode() {
            tracing::error!(path = %self.path.display(), error = %parse_error,
                "settings file is corrupt; read-only mode left it untouched");
            return;
        }
        let stamp = crate::server::security::now_ms();
        for attempt in 0..100 {
            let suffix = if attempt == 0 {
                format!("corrupt-{stamp}")
            } else {
                format!("corrupt-{stamp}-{attempt}")
            };
            let target = self.path.with_extension(format!("json.{suffix}"));
            if target.exists() {
                continue;
            }
            match std::fs::rename(&self.path, &target) {
                Ok(()) => {
                    tracing::error!(
                        path = %self.path.display(),
                        quarantined_to = %target.display(),
                        error = %parse_error,
                        "settings file is corrupt; quarantined it and fell back to defaults"
                    );
                    return;
                }
                Err(e) => {
                    tracing::error!(
                        path = %self.path.display(),
                        error = %parse_error,
                        rename_error = %e,
                        "settings file is corrupt and could not be quarantined;                          using defaults, next write will replace it"
                    );
                    return;
                }
            }
        }
        tracing::error!(
            path = %self.path.display(),
            error = %parse_error,
            "settings file is corrupt and no quarantine name was free; using defaults"
        );
    }

    /// Atomically persist `settings`. Returns the path written.
    pub fn save(&self, settings: &Settings) -> Result<PathBuf, String> {
        if settings.schema_version > 1 {
            return Err(format!(
                "settings schema_version {} is newer than this build understands (1); refusing to save and drop future fields",
                settings.schema_version
            ));
        }
        let existing: Option<serde_json::Value> = crate::read_regular_file_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok());
        if let Some(existing) = &existing {
            if existing
                .get("schema_version")
                .and_then(|v| v.as_u64())
                .is_some_and(|v| v > 1)
            {
                return Err(
                    "stored settings schema is newer than this build understands; refusing to overwrite it"
                        .into(),
                );
            }
        }
        let mut stamped = settings.clone();
        stamped.schema_version = 1;
        let errors = Settings::validate(&stamped);
        if !errors.is_empty() {
            return Err(errors.join("; "));
        }
        let mut payload = serde_json::to_value(&stamped)
            .map_err(|e| format!("serialize settings failed: {e}"))?;
        if let Some(existing) = existing {
            let template = serde_json::to_value(Settings::default())
                .unwrap_or(serde_json::Value::Null);
            preserve_unknown_fields(&existing, &mut payload, &template);
        }
        let payload = serde_json::to_string_pretty(&payload)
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

/// Carry fields this build does not know (written by a newer build)
/// through a save, without resurrecting known state the save deleted.
/// `template` is the default document: a key present in the template
/// is known schema, so its absence from `next` is a deliberate
/// deletion (e.g. a cleared provider selection override inside the
/// `provider_modes` map) and must stick. A key absent from the
/// template is unknown and is preserved verbatim. Dynamic maps
/// (empty-object template) keep their entries exactly as `next`
/// has them; only unknown fields inside surviving entries carry over.
fn preserve_unknown_fields(
    existing: &serde_json::Value,
    next: &mut serde_json::Value,
    template: &serde_json::Value,
) {
    let (Some(existing), Some(next)) = (existing.as_object(), next.as_object_mut()) else {
        return;
    };
    let template = template.as_object();
    let dynamic_map = template.is_some_and(|t| t.is_empty());
    for (key, value) in existing {
        let known = template.is_some_and(|t| t.contains_key(key));
        match next.get_mut(key) {
            None => {
                if !known && !dynamic_map {
                    next.insert(key.clone(), value.clone());
                }
            }
            Some(next_value) => {
                let child_template = template
                    .and_then(|t| t.get(key))
                    .cloned()
                    .unwrap_or_else(|| next_value.clone());
                preserve_unknown_fields(value, next_value, &child_template);
            }
        }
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

/// Resolve an incoming `egress_proxy_url` against the stored value.
///
/// Reads mask the password (`http://user:****@host`), so a client that
/// round-trips the document it was shown — a settings form saving every
/// field, a scripted GET→PATCH — would otherwise overwrite the real
/// credential with the literal mask. An incoming value that is exactly the
/// mask of the stored one therefore means "unchanged" and keeps the stored
/// secret. Any other mask-bearing value is rejected: it is either a stale
/// mask (the secret rotated since the read) or a placeholder, and storing
/// it would silently break egress. Send the real value, or `null` to clear.
pub fn resolve_masked_proxy_url(
    incoming: Option<String>,
    stored: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(value) = incoming else {
        return Ok(None);
    };
    // Blank clears like explicit null (api-type-clear family);
    // a padded value stores trimmed, the canonical form
    // validate_proxy_url_of already judges.
    let value = value.trim().to_string();
    if value.is_empty() {
        return Ok(None);
    }
    if !value.contains("****") {
        return Ok(Some(value));
    }
    if mask_proxy_url(stored).as_deref() == Some(value.trim()) {
        return Ok(stored.map(str::to_string));
    }
    Err(
        "proxy_defaults.egress_proxy_url: value contains a masked placeholder (****)          that does not match the stored secret; send the real URL or null to clear it"
            .to_string(),
    )
}

#[cfg(test)]
mod store_tests {
    use super::*;
    use crate::server::settings::{self, ProviderDefaults, ProxyDefaults};



    #[test]
    fn non_object_settings_document_is_quarantined() {
        for body in ["[]", "null", "\"text\"", "7"] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("settings.json"), body).unwrap();
            let loaded = SettingsStore::new(dir.path()).load();
            assert_eq!(loaded, Settings::default(), "{body}");
            assert!(!dir.path().join("settings.json").exists(), "{body}");
            assert!(std::fs::read_dir(dir.path()).unwrap().any(|e| e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".corrupt-")));
        }
    }
    #[test]
    fn stored_blank_clearable_optionals_load_as_cleared() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"proxy_defaults":{"egress_proxy_url":"  "},"ui":{"default_combo":" fast ","hidden_nav":[" "," docs "],"shell_pins":["providers "],"compression_presets":[{"name":" Mine ","settings":{}}]},"selection":{"cache_groups":{" conn-0 ":" org-a ","conn-0":"org-b"," ":"org-x","conn-1":"  "}}}"#,
        )
        .unwrap();
        let loaded = SettingsStore::new(dir.path()).load();
        assert_eq!(loaded.proxy_defaults.egress_proxy_url, None);
        assert_eq!(loaded.ui.default_combo.as_deref(), Some("fast"));
        assert_eq!(loaded.ui.hidden_nav, vec!["docs".to_string()]);
        assert_eq!(loaded.ui.shell_pins, vec!["providers".to_string()]);
        assert_eq!(loaded.ui.compression_presets[0].name, "Mine");
        // Exact unpadded id wins the trim collision (it was the
        // effective entry); blank id/label entries drop.
        assert_eq!(loaded.selection.cache_groups.len(), 1);
        assert_eq!(loaded.selection.cache_groups["conn-0"], "org-b");
    }

    #[test]
    fn stored_builtin_named_presets_rename_on_load() {
        // Created via the API before validation rejected built-in
        // names: load renames (numbered on collision), settings
        // preserved, so unrelated saves are not poisoned.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"ui":{"compression_presets":[{"name":"Safe","settings":{"mode":"lrc"}},{"name":" safe ","settings":{}},{"name":"Safe (custom)","settings":{}},{"name":"Mine","settings":{}}]}}"#,
        )
        .unwrap();
        let store = SettingsStore::new(dir.path());
        let loaded = store.load();
        let names: Vec<&str> = loaded
            .ui
            .compression_presets
            .iter()
            .map(|preset| preset.name.as_str())
            .collect();
        assert_eq!(
            names,
            ["Safe (custom 2)", "safe (custom 3)", "Safe (custom)", "Mine"]
        );
        assert_eq!(
            loaded.ui.compression_presets[0].settings,
            serde_json::json!({"mode": "lrc"})
        );
        assert!(settings::validate(&loaded).is_empty());
        // An unrelated save succeeds and persists the renamed form.
        store.update(|s| s.ui.log_page_size = 42).unwrap();
        let text = std::fs::read_to_string(dir.path().join("settings.json")).unwrap();
        assert!(text.contains("Safe (custom 2)"), "{text}");
    }

    #[test]
    fn future_schema_refuses_save_and_unknown_fields_survive() {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(dir.path());
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"schema_version":2,"future_group":{"x":1},"ui":{"locale":"zh-CN","future_ui":true}}"#,
        )
        .unwrap();
        let loaded = store.load();
        assert_eq!(loaded.schema_version, 2);
        assert_eq!(loaded.ui.locale, "en", "stored zh-CN migrates to en (English-only)");
        assert!(store.save(&loaded).is_err());
        let text = std::fs::read_to_string(dir.path().join("settings.json")).unwrap();
        assert!(text.contains("future_group"), "{text}");

        let dir2 = tempfile::tempdir().unwrap();
        let store2 = SettingsStore::new(dir2.path());
        std::fs::write(
            dir2.path().join("settings.json"),
            r#"{"schema_version":1,"future_group":{"x":1},"ui":{"locale":"en","future_ui":true}}"#,
        )
        .unwrap();
        store2.update(|s| s.ui.log_page_size = 42).unwrap();
        let text = std::fs::read_to_string(dir2.path().join("settings.json")).unwrap();
        assert!(text.contains("future_group") && text.contains("future_ui"), "{text}");
    }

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
    fn stored_sticky_window_folds_into_affinity_lifetime_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(dir.path());
        let mut doc = Settings::default();
        doc.mark_group_live("proxy_defaults");
        doc.proxy_defaults.sticky_session_window_seconds = 900;
        doc.selection.affinity_ttl_seconds = 1_800;
        // Write directly: save() would round-trip through load() only on
        // the next read, which is exactly the migration point.
        std::fs::write(
            dir.path().join(SETTINGS_FILE),
            serde_json::to_string(&doc).unwrap(),
        )
        .unwrap();

        let loaded = store.load();
        assert_eq!(loaded.selection.affinity_ttl_seconds, 900);
        assert_eq!(loaded.proxy_defaults.sticky_session_window_seconds, 0);

        // An inert (never-edited) sticky value must not take over.
        let mut inert = Settings::default();
        inert.proxy_defaults.sticky_session_window_seconds = 900;
        std::fs::write(
            dir.path().join(SETTINGS_FILE),
            serde_json::to_string(&inert).unwrap(),
        )
        .unwrap();
        let loaded = store.load();
        assert_eq!(
            loaded.selection.affinity_ttl_seconds,
            Settings::default().selection.affinity_ttl_seconds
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
        doc.ui.locale = "zh".into();
        assert!(
            settings::validate(&doc).iter().any(|e| e.contains("locale")),
            "new zh writes are rejected (English-only); stored zh migrates at load"
        );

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

    #[test]
    fn corrupt_settings_are_quarantined_not_clobbered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE);
        std::fs::write(&path, "{not json").unwrap();
        let store = SettingsStore::new(dir.path());

        assert_eq!(store.load(), Settings::default());
        // Original bytes survive under a quarantine name; the live path is
        // free for the next write instead of overwriting the corrupt copy.
        assert!(!path.exists());
        let quarantined: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with("settings.json.corrupt-"))
            .collect();
        assert_eq!(quarantined.len(), 1, "entries: {quarantined:?}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(&quarantined[0])).unwrap(),
            "{not json"
        );
        // A later write repairs the live file and leaves the quarantine alone.
        store
            .update(|s| s.provider_defaults.request_timeout_ms = 9_000)
            .unwrap();
        assert_eq!(store.load().provider_defaults.request_timeout_ms, 9_000);
        assert!(dir.path().join(&quarantined[0]).exists());
    }

    #[test]
    fn masked_egress_round_trip_keeps_the_stored_secret() {
        let stored = Some("http://user:s3cr3t@proxy.internal:8080");
        // The exact mask a GET returned means "unchanged".
        assert_eq!(
            resolve_masked_proxy_url(
                Some("http://user:****@proxy.internal:8080".into()),
                stored,
            )
            .unwrap()
            .as_deref(),
            stored
        );
        // A real new value passes through; null clears.
        assert_eq!(
            resolve_masked_proxy_url(Some("socks5://other:1080".into()), stored)
                .unwrap()
                .as_deref(),
            Some("socks5://other:1080")
        );
        assert_eq!(resolve_masked_proxy_url(None, stored).unwrap(), None);
        // A stale/foreign mask is rejected, never stored.
        assert!(resolve_masked_proxy_url(
            Some("http://user:****@elsewhere:8080".into()),
            stored,
        )
        .is_err());
        assert!(resolve_masked_proxy_url(
            Some("http://user:****@proxy.internal:8080".into()),
            None,
        )
        .is_err());
    }
}
