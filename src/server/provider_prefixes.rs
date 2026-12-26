//! Provider model-id prefix registry.
//!
//! Every provider owns a short prefix so callers can name one provider's
//! copy of a model unambiguously: `cf/glm-4.7-flash` vs `glm/glm-4.7-flash`.
//! The default prefix is the provider catalogue alias (`providers.json`,
//! the same `meta(id).alias` the dashboard shows); a custom provider's
//! default is its short slug — new custom ids are the slug itself (`ew`),
//! and a legacy `openai-compatible-ew` id defaults to `ew` too, with the
//! long spelling kept as a migration alias that still routes. An
//! operator may override any provider's prefix;
//! overrides persist to `$DATA_DIR/provider-prefixes.json` (same JSON
//! document pattern as capability overrides) and apply immediately to
//! every model-string parse entry point (chat funnel, combos, passthrough,
//! search) via [`crate::state::AppState::parse_model`].
//!
//! Resolution order for a `prefix/model` token, chosen so nothing that
//! routed before this registry existed changes meaning:
//! 1. an operator's custom prefix (explicit, wins over everything);
//! 2. the static provider alias table (`claude` → `anthropic`, …);
//! 3. a catalogue provider id itself (`cloudflare-ai/model`);
//! 4. the catalogue default alias (`cf` → `cloudflare-ai`), unless that
//!    provider has a custom prefix, which replaces its default.
//!
//! * `GET /v1/provider-prefixes` — every known provider's effective
//!   prefix, its default, and whether it is customised.
//! * `PUT /v1/provider-prefixes` — `{provider, prefix}` for one provider
//!   (`prefix: null` or `""` resets to the default), or
//!   `{prefixes: {provider: prefix|null, …}}` for an atomic batch.
//!
//! Both are management-gated. A persistence failure is reported as an
//! error and the in-memory map is left unchanged.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use crate::server::AppState;

/// Prefixes that name gateway machinery, never a provider. `auto/*` and
/// `combo/*` are virtual routers, `search/auto` the search router, and
/// `sonnet`/`opus`/`haiku` are bare-model aliases.
pub const RESERVED_PREFIXES: [&str; 7] = [
    "auto", "combo", "search", "no-think", "sonnet", "opus", "haiku",
];

const PROVIDER_CATALOG: &str = include_str!("dashboard_assets/providers.json");

/// Catalogue provider id → default prefix (its `alias`, else the id).
fn catalogue_defaults() -> &'static BTreeMap<String, String> {
    static DEFAULTS: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    DEFAULTS.get_or_init(|| {
        let parsed: serde_json::Value =
            serde_json::from_str(PROVIDER_CATALOG).unwrap_or_else(|_| json!([]));
        let mut map = BTreeMap::new();
        if let Some(rows) = parsed.as_array() {
            for row in rows {
                let Some(id) = row.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let alias = row
                    .get("alias")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|a| !a.is_empty())
                    .unwrap_or(id);
                map.entry(id.to_string())
                    .or_insert_with(|| alias.to_string());
            }
        }
        map
    })
}

/// Default prefix → provider, first catalogue row wins (the catalogue
/// carries one deliberate duplicate: `poe` and `poe-web` both alias to
/// `poe`; the canonical `poe` row comes first and keeps the token).
fn catalogue_by_prefix() -> &'static HashMap<String, String> {
    static BY_PREFIX: OnceLock<HashMap<String, String>> = OnceLock::new();
    BY_PREFIX.get_or_init(|| {
        let mut map = HashMap::new();
        // BTreeMap order is alphabetical, which would hand `poe` to
        // `poe-web`'s alias before `poe` itself; walk catalogue order.
        let parsed: serde_json::Value =
            serde_json::from_str(PROVIDER_CATALOG).unwrap_or_else(|_| json!([]));
        if let Some(rows) = parsed.as_array() {
            for row in rows {
                let Some(id) = row.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                if let Some(prefix) = catalogue_defaults().get(id) {
                    map.entry(prefix.clone())
                        .or_insert_with(|| id.to_string());
                }
            }
        }
        map
    })
}

pub fn is_reserved(prefix: &str) -> bool {
    RESERVED_PREFIXES.contains(&prefix)
}

/// Whether a token already names a catalogue provider (id or default
/// alias). Such a token can never be a custom provider's slug or
/// derived prefix: catalogue resolution wins, so it would misroute.
pub fn catalogue_collision(token: &str) -> bool {
    catalogue_defaults().contains_key(token) || catalogue_by_prefix().contains_key(token)
}

/// Short default prefix derived from a provider id alone, before
/// collision checks against the live provider set.
fn derived_default(provider: &str) -> String {
    if let Some(alias) = catalogue_defaults().get(provider) {
        return alias.clone();
    }
    crate::registry::short_provider_slug(provider).to_string()
}

/// [`ProviderPrefixStore::default_prefix`] without the store: the
/// derivation reads only catalogue/alias tables, so a snapshot
/// index can judge a provider outside its known set identically.
fn default_prefix_of(provider: &str) -> String {
    let derived = derived_default(provider);
    let collides = is_reserved(&derived)
        || (catalogue_defaults().contains_key(&derived) && derived != provider)
        || catalogue_by_prefix()
            .get(&derived)
            .is_some_and(|owner| owner != provider)
        || crate::registry::resolve_provider_alias(&derived)
            .is_some_and(|canonical| canonical != provider);
    if derived != provider && collides {
        return provider.to_string();
    }
    derived
}

/// A prefix is one model-string token: alphanumerics (either case; TS
/// prefixes like `DPSK` are uppercase) plus
/// `.`/`_`/`-` inside, never a slash (that is the separator), never
/// whitespace or circuit-store punctuation.
pub fn validate_prefix_shape(prefix: &str) -> Result<(), String> {
    if prefix.is_empty() {
        return Err("prefix must not be empty".into());
    }
    if prefix.len() > 64 {
        return Err("prefix is longer than 64 characters".into());
    }
    let mut chars = prefix.chars();
    let first = chars.next().unwrap_or_default();
    if !first.is_ascii_alphabetic() && !first.is_ascii_digit() {
        return Err(format!(
            "prefix '{prefix}' must start with a letter or digit"
        ));
    }
    if !prefix
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!(
            "prefix '{prefix}' may only contain letters, digits, '.', '_' and '-'"
        ));
    }
    if prefix.ends_with(['.', '_', '-']) {
        return Err(format!("prefix '{prefix}' must not end with punctuation"));
    }
    Ok(())
}

pub(crate) fn validate_provider_shape(provider: &str) -> Result<(), String> {
    if provider.is_empty() {
        return Err("provider must not be empty".into());
    }
    if provider.len() > 100
        || provider
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '|' | '='))
    {
        return Err(format!("provider '{provider}' is not a valid provider id"));
    }
    Ok(())
}

/// Persisted custom prefixes over the catalogue defaults.
pub struct ProviderPrefixStore {
    overrides: RwLock<BTreeMap<String, String>>,
    path: PathBuf,
    health: crate::StoreHealth,
    /// Bumped on every mutation (in `persist`): dashboard caches
    /// key on it so prefix edits show immediately, not after TTL.
    generation: std::sync::atomic::AtomicU64,
}

impl ProviderPrefixStore {
    pub fn new(data_dir: &Path) -> Self {
        let path = data_dir.join("provider-prefixes.json");
        let mut claimed = std::collections::HashSet::new();
        let (raw, load_error, write_blocked) =
            crate::load_json_map_salvage::<String, _>(&path, |provider, prefix| {
                validate_provider_shape(provider.trim()).is_ok()
                    && validate_prefix_shape(prefix.trim()).is_ok()
                    && !is_reserved(prefix.trim())
                    && claimed.insert(prefix.trim().to_string())
            });
        // A hand-edited or stale file must not poison routing: keep only
        // entries that would pass today's validation, first claim wins.
        let mut overrides = BTreeMap::new();
        for (provider, prefix) in raw {
            let provider = provider.trim().to_string();
            let prefix = prefix.trim().to_string();
            if validate_provider_shape(&provider).is_err()
                || validate_prefix_shape(&prefix).is_err()
                || is_reserved(&prefix)
                || overrides.values().any(|p| p == &prefix)
            {
                tracing::warn!(provider = %provider, prefix = %prefix,
                    "ignoring invalid stored provider prefix");
                continue;
            }
            overrides.insert(provider, prefix);
        }
        Self {
            overrides: RwLock::new(overrides),
            path,
            health: crate::StoreHealth::new(load_error, write_blocked),
            generation: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn reload(&self) {
        match crate::read_regular_file_to_string(&self.path) {
            Ok(text) => match serde_json::from_str::<BTreeMap<String, String>>(&text) {
                Ok(value) => {
                    *self.overrides.write().unwrap_or_else(|e| e.into_inner()) = value;
                    self.generation.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    self.health.clear_after_reload();
                }
                Err(e) => self.health.block_after_reload(format!(
                    "provider-prefixes.json is corrupt ({e}); writes blocked"
                )),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *self.overrides.write().unwrap_or_else(|e| e.into_inner()) = Default::default();
                self.generation.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.health.clear_after_reload();
            }
            Err(e) => self.health.block_after_reload(format!(
                "provider-prefixes.json cannot be read ({e}); writes blocked"
            )),
        }
    }

    pub fn overrides(&self) -> BTreeMap<String, String> {
        self.overrides
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The default for a provider: catalogue alias, else its short
    /// slug. A derived slug that collides with a catalogue id/alias, a
    /// static alias, or a reserved name cannot route to this provider,
    /// so the honest default is the full id (customisable as usual).
    pub fn default_prefix(&self, provider: &str) -> String {
        default_prefix_of(provider)
    }

    /// Default prefix taking the live provider set into account: when
    /// two known providers derive the same slug (legacy
    /// `openai-compatible-ew` beside `anthropic-compatible-ew`), the
    /// slug is ambiguous and each falls back to its full id.
    pub fn default_prefix_known(&self, provider: &str, known: &[String]) -> String {
        let derived = self.default_prefix(provider);
        if derived != provider
            && known
                .iter()
                .any(|other| other != provider && self.default_prefix(other) == derived)
        {
            return provider.to_string();
        }
        derived
    }

    /// The prefix callers should use for this provider right now.
    pub fn prefix_for(&self, provider: &str) -> String {
        self.overrides
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(provider)
            .cloned()
            .unwrap_or_else(|| self.default_prefix(provider))
    }

    /// [`Self::prefix_for`] with the live set, so an ambiguous derived
    /// slug displays as the full id that actually routes.
    pub fn prefix_for_known(&self, provider: &str, known: &[String]) -> String {
        self.overrides
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(provider)
            .cloned()
            .unwrap_or_else(|| self.default_prefix_known(provider, known))
    }

    /// Resolve a token against the live custom-provider set: the short
    /// slug of a legacy family id (`ew` -> `openai-compatible-ew`) and
    /// the legacy spelling of a short id (`openai-compatible-ew` ->
    /// `ew`, the migration alias for ids minted before short slugs).
    /// Only an unambiguous match routes; a custom prefix replaces the
    /// short default but never the legacy migration spelling.
    pub fn resolve_dynamic(&self, token: &str, known: &[String]) -> Option<String> {
        if token.is_empty() || is_reserved(token) {
            return None;
        }
        let migration = crate::registry::legacy_custom_kind(token).is_some();
        let slug = crate::registry::short_provider_slug(token);
        let mut found: Option<String> = None;
        for provider in known {
            if provider == token {
                continue;
            }
            let matches = if migration {
                provider == slug
            } else {
                crate::registry::legacy_custom_kind(provider).is_some()
                    && crate::registry::short_provider_slug(provider) == token
                    && self.default_prefix(provider) == token
            };
            if matches {
                if found.is_some() {
                    return None;
                }
                found = Some(provider.clone());
            }
        }
        let provider = found?;
        if !migration && self.is_custom(&provider) {
            return None;
        }
        Some(provider)
    }

    pub fn is_custom(&self, provider: &str) -> bool {
        self.overrides
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(provider)
    }

    /// Snapshot index for a batch of prefix queries against one
    /// known-provider set (the provider catalog asks prefix +
    /// default + custom per row; each answer rescanned `known`
    /// re-deriving every other provider's default, and re-locked
    /// the overrides map). Overrides and known defaults are read
    /// once here; verdicts match the per-query methods exactly.
    pub fn prefix_index(&self, known: &[String]) -> ProviderPrefixIndex {
        ProviderPrefixIndex::new(self.overrides(), known)
    }

    /// Resolve a model-string prefix token to a provider id, in the
    /// order documented at the top of this module. `None` means the
    /// token names no provider (a bare model with an inner slash).
    pub fn resolve(&self, token: &str) -> Option<String> {
        if token.is_empty() || is_reserved(token) {
            return None;
        }
        {
            let overrides = self.overrides.read().unwrap_or_else(|e| e.into_inner());
            if let Some((provider, _)) = overrides.iter().find(|(_, p)| p.as_str() == token) {
                return Some(provider.clone());
            }
        }
        if let Some(canonical) = crate::registry::resolve_provider_alias(token) {
            // A catalogue default alias that is also a static alias
            // (cf -> cloudflare-ai) stops routing once the operator
            // replaces that provider's prefix, like any default.
            let replaced_default = catalogue_defaults().get(canonical).is_some_and(|d| d == token)
                && self.is_custom(canonical);
            if !replaced_default {
                return Some(canonical.to_string());
            }
        }
        if catalogue_defaults().contains_key(token) {
            return Some(token.to_string());
        }
        if let Some(provider) = catalogue_by_prefix().get(token) {
            // A custom prefix replaces the default; the old default
            // token stops routing to that provider.
            if !self.is_custom(provider) {
                return Some(provider.clone());
            }
        }
        None
    }

    /// Validate a proposed override map against reserved names and
    /// collisions with every other known provider's effective prefix,
    /// provider id, and static alias. `extra_known` carries live ids
    /// the catalogue does not know (registry + connection providers).
    fn validate_map(
        &self,
        proposed: &BTreeMap<String, String>,
        extra_known: &[String],
    ) -> Result<(), String> {
        // Effective prefix of every known provider under the proposal.
        let mut effective: BTreeMap<String, String> = BTreeMap::new();
        for provider in catalogue_defaults().keys() {
            effective.insert(provider.clone(), self.default_prefix(provider));
        }
        for provider in extra_known {
            effective
                .entry(provider.clone())
                .or_insert_with(|| self.default_prefix_known(provider, extra_known));
        }
        for (provider, prefix) in proposed {
            effective.insert(provider.clone(), prefix.clone());
        }
        for (provider, prefix) in proposed {
            validate_provider_shape(provider)?;
            validate_prefix_shape(prefix)?;
            if is_reserved(prefix) {
                return Err(format!("prefix '{prefix}' is reserved"));
            }
            // Another provider already effectively owns this prefix.
            // (The catalogue's own poe/poe-web duplicate is a default,
            // never an override, so it cannot trip this.)
            for (other, other_prefix) in &effective {
                if other != provider && other_prefix == prefix {
                    return Err(format!(
                        "prefix '{prefix}' already belongs to provider '{other}'"
                    ));
                }
            }
            // The token is another provider's id.
            if prefix != provider && effective.contains_key(prefix) {
                return Err(format!(
                    "prefix '{prefix}' is the provider id of '{prefix}'"
                ));
            }
            // The token is a static alias for a different provider.
            if let Some(canonical) = crate::registry::resolve_provider_alias(prefix) {
                // Swapping away a catalogue default that is also a
                // static alias (cf) frees the token in the same batch.
                let freed_default = proposed.get(canonical).is_some_and(|p| p != prefix)
                    && catalogue_defaults().get(canonical).is_some_and(|d| d == prefix);
                if canonical != provider && !freed_default {
                    return Err(format!(
                        "prefix '{prefix}' already routes to provider '{canonical}'"
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn persist(&self, map: &BTreeMap<String, String>) -> Result<(), String> {
        self.health.check_persist("provider prefix store is read-only")?;
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let payload = serde_json::to_string_pretty(map)
            .map_err(|e| format!("serialize provider prefixes failed: {e}"))?;
        crate::write_secret_file(&self.path, &payload)
            .map_err(|e| format!("write provider prefixes failed: {e}"))
    }

    /// Apply `changes` (provider → new prefix, or `None`/empty to reset
    /// to the default) atomically: validate the whole resulting map,
    /// persist, then swap in memory. Setting a provider to its own
    /// default is a reset, not an override.
    pub fn apply(
        &self,
        changes: &[(String, Option<String>)],
        extra_known: &[String],
    ) -> Result<BTreeMap<String, String>, String> {
        // A prefix may only be set for a provider that exists (catalogue
        // or live registry/connection set). Setting one first would
        // persist an orphan override that hijacks the token for a
        // provider nobody created and silently applies if that id is
        // minted later. Resetting an orphan stays allowed so a stored
        // one can always be cleaned up.
        for (provider, prefix) in changes {
            let provider = provider.trim();
            validate_provider_shape(provider)?;
            let setting = prefix
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty() && *p != self.default_prefix(provider));
            if setting.is_some()
                && !catalogue_defaults().contains_key(provider)
                && !extra_known.iter().any(|known| known == provider)
            {
                return Err(format!(
                    "provider '{provider}' is not a known provider; create the provider before setting its prefix"
                ));
            }
        }
        let mut next = self.overrides();
        for (provider, prefix) in changes {
            let provider = provider.trim().to_string();
            validate_provider_shape(&provider)?;
            match prefix.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                Some(prefix) if prefix != self.default_prefix(&provider) => {
                    next.insert(provider, prefix.to_string());
                }
                _ => {
                    next.remove(&provider);
                }
            }
        }
        self.validate_map(&next, extra_known)?;
        self.persist(&next)?;
        *self.overrides.write().unwrap_or_else(|e| e.into_inner()) = next.clone();
        Ok(next)
    }

    /// One row per known provider for the management API.
    pub fn rows(&self, extra_known: &[String]) -> Vec<serde_json::Value> {
        let mut providers: Vec<String> = catalogue_defaults().keys().cloned().collect();
        for provider in extra_known.iter().chain(self.overrides().keys()) {
            if !providers.contains(provider) {
                providers.push(provider.clone());
            }
        }
        providers.sort();
        providers
            .into_iter()
            .map(|provider| {
                json!({
                    "provider": provider,
                    "prefix": self.prefix_for_known(&provider, extra_known),
                    "defaultPrefix": self.default_prefix_known(&provider, extra_known),
                    "custom": self.is_custom(&provider),
                })
            })
            .collect()
    }
}

/// Batch view built by [`ProviderPrefixStore::prefix_index`].
pub struct ProviderPrefixIndex {
    overrides: BTreeMap<String, String>,
    /// Known provider -> its derived default, derived once.
    defaults: HashMap<String, String>,
    /// Derived default -> (first known owner, another distinct
    /// known owner also derives it). Ambiguity in
    /// `default_prefix_known` is "some other known provider
    /// derives the same slug", which is exactly: an owner other
    /// than the queried provider exists.
    owners: HashMap<String, (String, bool)>,
}

impl ProviderPrefixIndex {
    fn new(overrides: BTreeMap<String, String>, known: &[String]) -> Self {
        let mut defaults: HashMap<String, String> = HashMap::new();
        let mut owners: HashMap<String, (String, bool)> = HashMap::new();
        for provider in known {
            if defaults.contains_key(provider) {
                continue;
            }
            let derived = default_prefix_of(provider);
            match owners.get_mut(&derived) {
                Some((_, multiple)) => *multiple = true,
                None => {
                    owners.insert(derived.clone(), (provider.clone(), false));
                }
            }
            defaults.insert(provider.clone(), derived);
        }
        Self {
            overrides,
            defaults,
            owners,
        }
    }

    /// [`ProviderPrefixStore::default_prefix_known`] against the
    /// snapshot. A provider outside the known set derives on the
    /// spot (catalogue tables only) and is judged against the
    /// known owners, exactly as the per-query scan judged it.
    pub fn default_prefix(&self, provider: &str) -> String {
        let derived = match self.defaults.get(provider) {
            Some(derived) => derived.clone(),
            None => default_prefix_of(provider),
        };
        if derived != provider {
            if let Some((owner, multiple)) = self.owners.get(&derived) {
                if *multiple || owner != provider {
                    return provider.to_string();
                }
            }
        }
        derived
    }

    /// [`ProviderPrefixStore::prefix_for_known`] against the snapshot.
    pub fn prefix_for(&self, provider: &str) -> String {
        self.overrides
            .get(provider)
            .cloned()
            .unwrap_or_else(|| self.default_prefix(provider))
    }

    /// [`ProviderPrefixStore::is_custom`] against the snapshot.
    pub fn is_custom(&self, provider: &str) -> bool {
        self.overrides.contains_key(provider)
    }
}

pub(crate) fn known_provider_ids(state: &AppState) -> Vec<String> {
    let mut ids = state.registry.ids();
    for provider in state.provider_connections.provider_ids() {
        if !ids.contains(&provider) {
            ids.push(provider);
        }
    }
    ids
}

fn payload(state: &AppState) -> serde_json::Value {
    json!({
        "prefixes": state.provider_prefixes.rows(&known_provider_ids(state)),
        "reserved": RESERVED_PREFIXES,
    })
}

/// Routes this module owns; merged in [`crate::server::build_router`].
pub fn router() -> axum::Router<Arc<AppState>> {
    use axum::routing::get;
    axum::Router::new().route(
        "/v1/provider-prefixes",
        get(list_get).put(update_put),
    )
}

fn require_management_or_reply(state: &Arc<AppState>, headers: &HeaderMap) -> Option<Response> {
    match crate::server::auth::require_management(state, headers) {
        Ok(()) => None,
        Err(error) => Some(error.into()),
    }
}

/// `GET /v1/provider-prefixes`
pub async fn list_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    (StatusCode::OK, Json(payload(&state))).into_response()
}

/// `PUT /v1/provider-prefixes` — `{provider, prefix}` or
/// `{prefixes: {provider: prefix|null}}`. Empty/null resets to default.
pub async fn update_put(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let parsed: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return crate::errors::ApiError::new(400, format!("invalid prefix body: {e}")).into()
        }
    };
    let mut changes: Vec<(String, Option<String>)> = Vec::new();
    if let Some(map) = parsed.get("prefixes").and_then(|v| v.as_object()) {
        for (provider, prefix) in map {
            match prefix {
                serde_json::Value::Null => changes.push((provider.clone(), None)),
                serde_json::Value::String(s) => {
                    changes.push((provider.clone(), Some(s.clone())))
                }
                _ => {
                    return crate::errors::ApiError::new(
                        400,
                        format!("prefix for '{provider}' must be a string or null"),
                    )
                    .into()
                }
            }
        }
    } else if let Some(provider) = parsed.get("provider").and_then(|v| v.as_str()) {
        match parsed.get("prefix") {
            Some(serde_json::Value::String(s)) => {
                changes.push((provider.to_string(), Some(s.clone())))
            }
            Some(serde_json::Value::Null) | None => {
                changes.push((provider.to_string(), None))
            }
            _ => {
                return crate::errors::ApiError::new(400, "prefix must be a string or null")
                    .into()
            }
        }
    } else {
        return crate::errors::ApiError::new(
            400,
            "body must be {provider, prefix} or {prefixes: {provider: prefix}}",
        )
        .into();
    }
    if changes.is_empty() {
        return crate::errors::ApiError::new(400, "no prefix changes supplied").into();
    }
    let _gate = crate::server::admin::gate_apply_lock();
    {
        let touches = changes.iter().any(|(provider, prefix)| {
            let provider = provider.trim();
            let next = prefix
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| state.provider_prefixes.default_prefix(provider));
            if state.provider_prefixes.prefix_for(provider) == next {
                return false;
            }
            crate::server::admin::internal_provider_touched(&state, provider)
                || crate::server::admin::internal_provider_touched(&state, &next)
                || crate::server::admin::internal_provider_touched(
                    &state,
                    &state.provider_prefixes.prefix_for(provider),
                )
        });
        if let Err(e) = crate::server::admin::internal_routing_gate(
            &state,
            &headers,
            touches,
            "changing a provider prefix for an internal provider connection",
        ) {
            return e.into();
        }
    }
    match state
        .provider_prefixes
        .apply(&changes, &known_provider_ids(&state))
    {
        Ok(_) => {
            for (provider, prefix) in &changes {
                state.audit(
                    "provider_prefix.update",
                    format!(
                        "provider={provider} prefix={}",
                        state.provider_prefixes.prefix_for(provider)
                    ),
                    true,
                );
                let _ = prefix;
            }
            (StatusCode::OK, Json(payload(&state))).into_response()
        }
        Err(message) => crate::errors::ApiError::new(400, message).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, ProviderPrefixStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ProviderPrefixStore::new(dir.path());
        (dir, store)
    }

    #[test]
    fn defaults_are_catalogue_aliases_and_route() {
        let (_dir, store) = store();
        assert_eq!(store.prefix_for("cloudflare-ai"), "cf");
        assert_eq!(store.prefix_for("anthropic"), "anthropic");
        assert_eq!(store.resolve("cf").as_deref(), Some("cloudflare-ai"));
        assert_eq!(
            store.resolve("cloudflare-ai").as_deref(),
            Some("cloudflare-ai")
        );
        // Static aliases keep their meaning over catalogue rows.
        assert_eq!(store.resolve("claude").as_deref(), Some("anthropic"));
        assert_eq!(store.resolve("glm").as_deref(), Some("glm"));
        // Catalogue duplicate: canonical poe keeps the token.
        assert_eq!(store.resolve("poe").as_deref(), Some("poe"));
        // Reserved virtual routers never resolve to a provider.
        assert_eq!(store.resolve("auto"), None);
        assert_eq!(store.resolve("combo"), None);
        assert_eq!(store.resolve("nope-not-a-provider"), None);
    }

    #[test]
    fn custom_prefix_replaces_default_and_persists() {
        let (dir, store) = store();
        store
            .apply(
                &[("cloudflare-ai".into(), Some("cloud".into()))],
                &[],
            )
            .unwrap();
        assert_eq!(store.prefix_for("cloudflare-ai"), "cloud");
        assert!(store.is_custom("cloudflare-ai"));
        assert_eq!(store.resolve("cloud").as_deref(), Some("cloudflare-ai"));
        // The replaced default stops routing; the canonical id still does.
        assert_eq!(store.resolve("cf"), None);
        assert_eq!(
            store.resolve("cloudflare-ai").as_deref(),
            Some("cloudflare-ai")
        );

        let reloaded = ProviderPrefixStore::new(dir.path());
        assert_eq!(reloaded.prefix_for("cloudflare-ai"), "cloud");

        // Reset via null and via setting the default itself.
        reloaded
            .apply(&[("cloudflare-ai".into(), None)], &[])
            .unwrap();
        assert_eq!(reloaded.prefix_for("cloudflare-ai"), "cf");
        assert!(!reloaded.is_custom("cloudflare-ai"));
        assert_eq!(reloaded.resolve("cf").as_deref(), Some("cloudflare-ai"));
    }

    #[test]
    fn collisions_and_reserved_prefixes_are_rejected() {
        let (_dir, store) = store();
        // Another provider's default prefix.
        assert!(store
            .apply(&[("glm".into(), Some("cf".into()))], &[])
            .is_err());
        // Another provider's id.
        assert!(store
            .apply(&[("glm".into(), Some("anthropic".into()))], &[])
            .is_err());
        // A static alias for a different provider.
        assert!(store
            .apply(&[("glm".into(), Some("claude".into()))], &[])
            .is_err());
        // Reserved virtual-router names.
        for reserved in RESERVED_PREFIXES {
            assert!(
                store
                    .apply(&[("glm".into(), Some(reserved.into()))], &[])
                    .is_err(),
                "{reserved} must be reserved"
            );
        }
        // Shape: slash, whitespace, trailing punctuation. Uppercase is valid
        // (TS prefixes like DPSK), covered by the import tests.
        for bad in ["a/b", "a b", "cloud-", "-cloud", ""] {
            if bad.is_empty() {
                continue; // empty means reset, covered above
            }
            assert!(
                store.apply(&[("glm".into(), Some(bad.into()))], &[]).is_err(),
                "{bad:?} must be rejected"
            );
        }
        // Nothing was persisted by the rejected writes.
        assert_eq!(store.prefix_for("glm"), "glm");
        assert!(store.overrides().is_empty());
    }

    #[test]
    fn batch_is_atomic_and_swaps_are_allowed() {
        let (_dir, store) = store();
        // Two providers swapping prefixes in one batch is fine; doing
        // it one at a time would collide with the other's default.
        store
            .apply(
                &[
                    ("cloudflare-ai".into(), Some("firefly".into())),
                    ("adobe-firefly".into(), Some("cf".into())),
                ],
                &[],
            )
            .unwrap();
        assert_eq!(store.resolve("firefly").as_deref(), Some("cloudflare-ai"));
        assert_eq!(store.resolve("cf").as_deref(), Some("adobe-firefly"));
        // A batch with one bad entry changes nothing.
        assert!(store
            .apply(
                &[
                    ("anthropic".into(), Some("ant".into())),
                    ("openai".into(), Some("auto".into())),
                ],
                &[],
            )
            .is_err());
        assert_eq!(store.prefix_for("anthropic"), "anthropic");
    }

    #[test]
    fn dynamic_provider_defaults_to_short_slug_and_can_be_customised() {
        let (_dir, store) = store();
        let known = vec!["openai-compatible-ew".to_string()];
        // Legacy family id: default prefix is the short slug, and the
        // slug routes back to the legacy id.
        assert_eq!(store.prefix_for("openai-compatible-ew"), "ew");
        assert_eq!(
            store.resolve_dynamic("ew", &known).as_deref(),
            Some("openai-compatible-ew")
        );
        // New short id: the legacy spelling is a migration alias.
        let short_known = vec!["ew".to_string()];
        assert_eq!(store.prefix_for("ew"), "ew");
        assert_eq!(
            store.resolve_dynamic("openai-compatible-ew", &short_known).as_deref(),
            Some("ew")
        );
        assert_eq!(
            store.resolve_dynamic("anthropic-compatible-ew", &short_known).as_deref(),
            Some("ew")
        );
        // Another provider cannot claim the derived slug.
        assert!(store.apply(&[("glm".into(), Some("ew".into()))], &known).is_err());
        // A custom prefix replaces the short default for a legacy id,
        // but the migration spelling of a short id keeps routing.
        store
            .apply(
                &[("openai-compatible-ew".into(), Some("ewx".into()))],
                &known,
            )
            .unwrap();
        assert_eq!(store.resolve_dynamic("ew", &known), None);
        assert_eq!(
            store.resolve("ewx").as_deref(),
            Some("openai-compatible-ew")
        );
        // Colliding with a live dynamic id is rejected too.
        assert!(store
            .apply(&[("glm".into(), Some("openai-compatible-ew".into()))], &known)
            .is_err());
    }

    #[test]
    fn prefix_for_unknown_provider_is_rejected_but_orphan_reset_works() {
        let (dir, store) = store();
        // Setting a prefix before the provider exists would persist an
        // orphan override hijacking the token.
        let err = store
            .apply(&[("not-yet-created".into(), Some("nyc".into()))], &[])
            .unwrap_err();
        assert!(err.contains("not a known provider"), "{err}");
        assert!(store.overrides().is_empty());
        assert_eq!(store.resolve("nyc"), None);
        // The same write is fine once the provider is known live.
        store
            .apply(
                &[("not-yet-created".into(), Some("nyc".into()))],
                &["not-yet-created".to_string()],
            )
            .unwrap();
        assert_eq!(store.resolve("nyc").as_deref(), Some("not-yet-created"));

        // A stored orphan (hand-edited file, deleted provider) can
        // always be reset, and resetting does not need it to be known.
        std::fs::write(
            dir.path().join("provider-prefixes.json"),
            r#"{"ghost-provider":"ghost"}"#,
        )
        .unwrap();
        let reloaded = ProviderPrefixStore::new(dir.path());
        assert_eq!(reloaded.resolve("ghost").as_deref(), Some("ghost-provider"));
        reloaded
            .apply(&[("ghost-provider".into(), None)], &[])
            .unwrap();
        assert!(reloaded.overrides().is_empty());
        assert_eq!(reloaded.resolve("ghost"), None);
    }

    #[test]
    fn ambiguous_or_colliding_derived_slugs_fall_back_to_full_id() {
        let (_dir, store) = store();
        // Two legacy families deriving one slug: neither claims it.
        let known = vec![
            "openai-compatible-ew".to_string(),
            "anthropic-compatible-ew".to_string(),
        ];
        assert_eq!(store.resolve_dynamic("ew", &known), None);
        assert_eq!(
            store.prefix_for_known("openai-compatible-ew", &known),
            "openai-compatible-ew"
        );
        // A slug that is already a catalogue alias/id never derives.
        assert_eq!(store.prefix_for("openai-compatible-cf"), "openai-compatible-cf");
        assert_eq!(
            store.prefix_for("openai-compatible-openai"),
            "openai-compatible-openai"
        );
    }
}
