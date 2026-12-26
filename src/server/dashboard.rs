//! Embedded web dashboard + PWA shell (parity-lite of the original's
//! Next.js dashboard at `src/app/(dashboard)`; served directly by the
//! gateway so no Node runtime is needed).

use crate::state::AppState;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// TTL for cached dashboard aggregate responses. Home and Usage each fire
/// both `/v1/usage/analytics` and `/v1/stats/providers`, and each of those
/// scans the full durable history (283k rows on an imported install) — the
/// pair alone made home take seconds. Five seconds of staleness on an
/// aggregate board is invisible; the live history sample stays uncached.
const DASHBOARD_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5);

pub fn combo_usage_json(
    state: &AppState,
    provider: &str,
    connection_id: Option<&str>,
) -> serde_json::Value {
    combo_usage_index(state)(state, provider, connection_id)
}

/// Combo-usage index for a batch of provider/account queries:
/// the managed store is cloned and every combo name's root/nested
/// definitions are derived once, when the index is built, instead
/// of once per provider a listing renders (`/v1/providers`, the
/// provider catalog and provider quotas each asked per row, so
/// listing N providers rescanned every combo definition N times).
/// The returned closure judges one provider/account per call
/// against that snapshot; traversal, pin/subset semantics,
/// verdicts and combo order are exactly `combo_usage_json`'s.
/// Per-query state stays per query: each call gets its own visit
/// budget and auto-roster memo, so one provider's walk can never
/// spend or memoise another provider's verdict.
pub fn combo_usage_index(
    state: &AppState,
) -> impl Fn(&AppState, &str, Option<&str>) -> serde_json::Value {
    // Dispatch semantics, exactly: the innermost pin wins, the
    // innermost subset wins independently, and a candidate carrying
    // both must satisfy pin AND subset. The leaf provider is the
    // canonical id dispatch resolves (`cf/model` counts for its
    // canonical provider, never the raw token). Disabled
    // combos/steps still count: deleting the account would break
    // re-enabling them, which is what this warning exists for.
    // Access note: an innermost pin naming another account of the
    // same provider/model does not widen a restricted key — the
    // deny-whole gate judges configured provider/model members
    // regardless of pin/subset, so the member was already in scope.
    // One definition step: (target, pin, subset).
    type ComboStep = (String, Option<String>, Vec<String>);
    // Per name: (root definitions, nested definitions).
    type ComboDefinitions =
        std::collections::HashMap<String, (Vec<Vec<ComboStep>>, Vec<Vec<ComboStep>>)>;
    // Definitions of one combo name, in dispatch precedence.
    // Root: resolution tries every enabled managed mirror, then
    // every config mirror, serving the first that fields a
    // candidate — usage must count them all, or deleting an
    // account only the second mirror uses reads as safe. A
    // disabled managed definition counts only when nothing
    // enabled/config stands in its place (delete warning trail).
    // Nested: combo_reference takes the first enabled managed,
    // else the first config — later mirrors never dispatch nested.
    fn definitions_of(
        managed: &[&crate::server::combos_admin::ManagedCombo],
        config: &[&crate::config::ComboConfig],
        root: bool,
    ) -> Vec<Vec<ComboStep>> {
        let managed_steps = |combo: &crate::server::combos_admin::ManagedCombo| {
            // Dispatch expands `providers`; `targets` are step
            // metadata matched positionally by spec (stale or
            // hand-edited mirrors diverge). Count the union:
            // every provider spec with its matched target's
            // restriction, plus unmatched targets (disabled-step
            // delete-warning trail). Targets-only counting
            // undercounted providers-only members.
            let mut meta: std::collections::HashMap<
                &str,
                std::collections::VecDeque<usize>,
            > = std::collections::HashMap::new();
            for (index, target) in combo.targets.iter().enumerate() {
                if target.enabled {
                    meta.entry(target.target.as_str()).or_default().push_back(index);
                }
            }
            let mut matched = vec![false; combo.targets.len()];
            let mut steps: Vec<ComboStep> = Vec::new();
            for spec in &combo.providers {
                let spec_name = spec
                    .rsplit_once('=')
                    .map(|(head, _)| head)
                    .filter(|head| !head.is_empty())
                    .unwrap_or(spec.as_str());
                let target_index = meta
                    .get_mut(spec.as_str())
                    .and_then(|queue| queue.pop_front())
                    .or_else(|| meta.get_mut(spec_name).and_then(|queue| queue.pop_front()));
                match target_index {
                    Some(index) => {
                        matched[index] = true;
                        let target = &combo.targets[index];
                        steps.push((
                            spec.clone(),
                            target.connection_id.clone(),
                            target.allowed_connection_ids.clone(),
                        ));
                    }
                    None => steps.push((spec.clone(), None, Vec::new())),
                }
            }
            for (index, target) in combo.targets.iter().enumerate() {
                if !matched[index] && !target.target.trim().is_empty() {
                    steps.push((
                        target.target.clone(),
                        target.connection_id.clone(),
                        target.allowed_connection_ids.clone(),
                    ));
                }
            }
            steps
        };
        let config_steps = |combo: &crate::config::ComboConfig| {
            combo
                .providers
                .iter()
                .map(|spec| (spec.clone(), None, Vec::new()))
                .collect::<Vec<_>>()
        };
        if root {
            let mut definitions: Vec<_> = managed
                .iter()
                .filter(|c| c.enabled)
                .map(|c| managed_steps(c))
                .filter(|steps| !steps.is_empty())
                .collect();
            definitions.extend(
                config
                    .iter()
                    .map(|c| config_steps(c))
                    .filter(|steps| !steps.is_empty()),
            );
            if definitions.is_empty() {
                // Every disabled mirror counts, not just the first:
                // re-enabling any of them makes it the definition
                // dispatch serves, so each one's accounts need the
                // delete warning.
                definitions.extend(
                    managed
                        .iter()
                        .map(|c| managed_steps(c))
                        .filter(|steps| !steps.is_empty()),
                );
            }
            definitions
        } else if let Some(enabled) = managed.iter().find(|c| c.enabled) {
            vec![managed_steps(enabled)]
        } else if let Some(first_config) = config.first() {
            vec![config_steps(first_config)]
        } else if !managed.is_empty() {
            // Nested and every mirror disabled: same all-mirrors
            // delete-warning rule as the root case above.
            managed
                .iter()
                .map(|c| managed_steps(c))
                .filter(|steps| !steps.is_empty())
                .collect()
        } else {
            Vec::new()
        }
    }
    // Can this restriction ever serve `provider` (provider-level
    // query)? A known pin/subset account of another provider, or a
    // pin outside the subset, never dispatches here. Unknown ids
    // (deleted since the combo was written) still count: the combo
    // names this provider and the operator needs the trail.
    fn restriction_can_serve(
        state: &AppState,
        provider: &str,
        pin: Option<&str>,
        subset: &[String],
    ) -> bool {
        if let Some(pin) = pin {
            if !subset.is_empty() && !subset.iter().any(|id| id == pin) {
                return false;
            }
            return match state.provider_connections.get(pin) {
                Some(connection) => state.resolve_provider_token(&connection.provider) == provider,
                None => true,
            };
        }
        if subset.is_empty() {
            return true;
        }
        subset
            .iter()
            .any(|id| match state.provider_connections.get(id) {
                Some(connection) => state.resolve_provider_token(&connection.provider) == provider,
                None => true,
            })
    }
    fn account_hit(
        state: &AppState,
        provider: &str,
        connection_id: Option<&str>,
        pin: Option<&str>,
        subset: &[String],
    ) -> bool {
        match connection_id {
            Some(id) => {
                pin.is_none_or(|pin| pin == id)
                    && (subset.is_empty() || subset.iter().any(|allowed| allowed == id))
            }
            None => restriction_can_serve(state, provider, pin, subset),
        }
    }
    // `true` means "counts as used": a proven hit, or the visit
    // budget ran out with steps still unexamined. Exhaustion must
    // never read as unused — this feeds the delete warning, so an
    // unprovable combo warns (fail-safe) instead of clearing the
    // account for deletion. Depth/cycle pruning stays exact
    // (`false`): dispatch prunes those branches too. A proven hit
    // returns at once so later roots keep their share of the
    // budget instead of paying for an already-decided verdict.
    #[allow(clippy::too_many_arguments)]
    fn walk(
        state: &AppState,
        definitions: &ComboDefinitions,
        name: &str,
        inherited_pin: Option<&str>,
        inherited_subset: &[String],
        chain: &mut Vec<String>,
        provider: &str,
        connection_id: Option<&str>,
        depth: usize,
        root: bool,
        visits: &mut usize,
        auto_memo: &mut std::collections::HashMap<&'static str, bool>,
    ) -> bool {
        if depth > crate::router::combo::MAX_COMBO_DEPTH || chain.iter().any(|seen| seen == name) {
            return false;
        }
        let Some((root_definitions, nested_definitions)) = definitions.get(name) else {
            return false;
        };
        let selected = if root {
            root_definitions
        } else {
            nested_definitions
        };
        if selected.is_empty() {
            return false;
        }
        chain.push(name.to_string());
        for steps in selected {
            for (target, step_pin, step_subset) in steps {
                // Charge every step before any skip path, as in
                // dispatch/search expansion: depth/cycle alone do
                // not bound a diamond of repeated nested steps
                // (8 repeats over 8 nestings is ~19M step visits
                // whose leaves may all miss this provider).
                if *visits == 0 {
                    chain.pop();
                    return true;
                }
                *visits -= 1;
                // Innermost wins, independently per kind: this step's
                // pin/subset override the enclosing step's only when set,
                // exactly as expansion fills unset fields outward-in.
                let pin = step_pin.as_deref().or(inherited_pin);
                let subset: &[String] = if step_subset.is_empty() {
                    inherited_subset
                } else {
                    step_subset
                };
                let (head, _, _) = crate::router::combo::parse_provider_spec(target);
                let spec_name = target
                    .rsplit_once('=')
                    .map(|(head, _)| head)
                    .filter(|head| !head.is_empty())
                    .unwrap_or(target);
                let is_provider = state.registry.contains(&head);
                if !is_provider {
                    if let Some(canonical) = crate::router::combo::canonical_auto_name(spec_name) {
                        if pin.is_none() && subset.is_empty() {
                            // Unrestricted auto step: the roster is
                            // dynamic, so usage is roster membership
                            // for this provider (dispatch expansion),
                            // never "counts for nobody". Any account
                            // of a roster provider may serve it.
                            // Roster membership depends only on
                            // (canonical, provider) and provider is
                            // fixed per call; memoise so a diamond
                            // of auto steps cannot re-scan the
                            // roster per charged visit.
                            let member = *auto_memo.entry(canonical).or_insert_with(|| {
                                crate::router::combo::auto_usage_contains(
                                    state, canonical, provider,
                                )
                            });
                            if member {
                                chain.pop();
                                return true;
                            }
                        } else {
                            // Restricted auto step: only its pin/subset
                            // accounts can serve. An unknown id (deleted
                            // since the combo was written) still counts,
                            // exactly as a leaf step's unknown pin does:
                            // the combo names that account and the
                            // operator needs the trail, and provider-level
                            // we cannot prove it belonged elsewhere.
                            let restricted_ids: Vec<&str> = match pin {
                                Some(pin) => vec![pin],
                                None => subset.iter().map(String::as_str).collect(),
                            };
                            let pin_in_subset = pin.is_none_or(|pin| {
                                subset.is_empty() || subset.iter().any(|id| id == pin)
                            });
                            if pin_in_subset
                                && restricted_ids.iter().any(|id| match connection_id {
                                    Some(wanted) => wanted == *id,
                                    // Unknown id: account-level trail
                                    // only. Counting it for every
                                    // provider fabricated usage on
                                    // providers it never named.
                                    None => match state.provider_connections.get(id) {
                                        Some(connection) => {
                                            state.resolve_provider_token(&connection.provider)
                                                == provider
                                        }
                                        None => false,
                                    },
                                })
                            {
                                chain.pop();
                                return true;
                            }
                        }
                        continue;
                    }
                }
                let nested = spec_name.strip_prefix("combo/").unwrap_or(spec_name);
                if !is_provider && definitions.contains_key(nested) {
                    if walk(
                        state,
                        definitions,
                        nested,
                        pin,
                        subset,
                        chain,
                        provider,
                        connection_id,
                        depth + 1,
                        false,
                        visits,
                        auto_memo,
                    ) {
                        chain.pop();
                        return true;
                    }
                    continue;
                }
                if state.resolve_provider_token(&head) != provider {
                    continue;
                }
                if account_hit(state, provider, connection_id, pin, subset) {
                    chain.pop();
                    return true;
                }
            }
        }
        chain.pop();
        false
    }
    // One snapshot for the whole batch: the managed store is
    // cloned once and every name's root/nested definitions are
    // derived from it (store-sized work), instead of
    // `combos.list()` cloning the store again at every node the
    // walk visits or for every provider a listing renders.
    let managed = state.combos.list();
    let mut managed_by_name: std::collections::HashMap<
        &str,
        Vec<&crate::server::combos_admin::ManagedCombo>,
    > = std::collections::HashMap::new();
    for combo in &managed {
        managed_by_name
            .entry(combo.name.as_str())
            .or_default()
            .push(combo);
    }
    let mut config_by_name: std::collections::HashMap<&str, Vec<&crate::config::ComboConfig>> =
        std::collections::HashMap::new();
    for combo in &state.config.combos {
        config_by_name
            .entry(combo.name.as_str())
            .or_default()
            .push(combo);
    }
    let mut names: Vec<String> = managed_by_name
        .keys()
        .chain(config_by_name.keys())
        .map(|name| name.to_string())
        .collect();
    names.sort();
    names.dedup();
    let definitions: ComboDefinitions =
        names
            .iter()
            .map(|name| {
                let managed_mirrors = managed_by_name
                    .get(name.as_str())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let config_mirrors = config_by_name
                    .get(name.as_str())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                (
                    name.clone(),
                    (
                        definitions_of(managed_mirrors, config_mirrors, true),
                        definitions_of(managed_mirrors, config_mirrors, false),
                    ),
                )
            })
            .collect();
    move |state, provider, connection_id| {
        let provider = state.resolve_provider_token(provider);
        // One visit budget for the whole query, not per root:
        // every root is walked, so a per-root budget would still
        // scale with the number of planted diamond roots. Roots
        // the budget never reaches count as used (see `walk`),
        // never as unused. The budget and the auto-roster memo
        // are fresh per query, never shared across the batch:
        // both encode this provider's verdicts only.
        let mut visits = crate::router::combo::MAX_EXPANSION_VISITS;
        let mut auto_memo: std::collections::HashMap<&'static str, bool> =
            std::collections::HashMap::new();
        let combos: Vec<String> = names
            .iter()
            .filter(|name| {
                walk(
                    state,
                    &definitions,
                    name,
                    None,
                    &[],
                    &mut Vec::new(),
                    &provider,
                    connection_id,
                    0,
                    true,
                    &mut visits,
                    &mut auto_memo,
                )
            })
            .cloned()
            .collect();
        serde_json::json!({ "count": combos.len(), "combos": combos })
    }
}

fn success_rate_pct(requests: u64, errors: u64) -> f64 {
    if requests == 0 {
        0.0
    } else {
        (((requests - errors) as f64 / requests as f64) * 1000.0).round() / 10.0
    }
}

fn dashboard_cache_get(state: &AppState, key: &str) -> Option<bytes::Bytes> {
    let cache = state
        .dashboard_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (stored_at, body) = cache.get(key)?;
    (stored_at.elapsed() < DASHBOARD_CACHE_TTL).then(|| body.clone())
}

/// Hard bounds on the aggregate cache, on top of the TTL. Keys carry
/// generation counters, so an edit-heavy session mints a fresh key (and
/// a fresh ~255KB catalog body) per edit; TTL-only retention kept every
/// generation's body until a later put happened to sweep. The live set
/// is five surfaces, so 16 entries / 4MiB never evicts a working entry.
const DASHBOARD_CACHE_MAX_ENTRIES: usize = 16;
const DASHBOARD_CACHE_MAX_BYTES: usize = 4 * 1024 * 1024;

fn dashboard_cache_put(state: &AppState, key: String, body: bytes::Bytes) {
    let mut cache = state
        .dashboard_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.retain(|_, (stored_at, _)| stored_at.elapsed() < DASHBOARD_CACHE_TTL);
    cache.insert(key, (std::time::Instant::now(), body));
    while cache.len() > DASHBOARD_CACHE_MAX_ENTRIES
        || cache.values().map(|(_, body)| body.len()).sum::<usize>() > DASHBOARD_CACHE_MAX_BYTES
    {
        let Some(oldest) = cache
            .iter()
            .min_by_key(|(_, (stored_at, _))| *stored_at)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        cache.remove(&oldest);
    }
}

/// Single-flight locks for cached dashboard computes, one per surface.
/// Without these, cache expiry under concurrent load stampeded: the
/// perf gate (16 workers, 400k history rows) saw 16 simultaneous
/// full-history analytics scans, ~800MB RSS and multi-second p95s
/// everywhere as tokio workers saturated. One compute runs (on a
/// blocking thread, so health/chat keep their workers), the rest
/// wait asynchronously and then hit the fresh cache entry.
static ANALYTICS_COMPUTE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static STATS_PROVIDERS_COMPUTE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static COMBO_HEALTH_COMPUTE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static PROVIDER_CATALOG_COMPUTE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static CACHE_HEALTH_COMPUTE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn cached_dashboard_body(
    state: Arc<AppState>,
    key: String,
    lock: &'static tokio::sync::Mutex<()>,
    compute: impl FnOnce(&AppState) -> serde_json::Value + Send + 'static,
) -> bytes::Bytes {
    if let Some(body) = dashboard_cache_get(&state, &key) {
        return body;
    }
    // Detached: the lock + compute live in a spawned task, so a
    // disconnecting holder cannot drop the guard mid-compute and
    // discard the result every waiter queued for.
    let task = tokio::spawn(async move {
        let _guard = lock.lock().await;
        if let Some(body) = dashboard_cache_get(&state, &key) {
            return body;
        }
        let st = state.clone();
        // Serialise once, inside the blocking compute: cache hits
        // then clone a refcounted Bytes instead of a JSON tree.
        let computed = tokio::task::spawn_blocking(move || {
            serde_json::to_vec(&compute(&st)).unwrap_or_else(|_| b"{}".to_vec())
        })
        .await;
        match computed {
            Ok(body) => {
                let body = bytes::Bytes::from(body);
                dashboard_cache_put(&state, key, body.clone());
                body
            }
            Err(e) => {
                tracing::warn!(error = %e, "dashboard compute panicked");
                bytes::Bytes::from(
                    crate::errors::ApiError::new(500, "dashboard compute failed")
                        .to_json()
                        .to_string(),
                )
            }
        }
    });
    match task.await {
        Ok(body) => body,
        Err(e) => {
            tracing::warn!(error = %e, "dashboard compute task failed");
            bytes::Bytes::from(
                crate::errors::ApiError::new(500, "dashboard compute failed")
                    .to_json()
                    .to_string(),
            )
        }
    }
}

/// JSON response from pre-serialised cached bytes.
fn cached_json(body: bytes::Bytes) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::HeaderName::from_static("x-omniroute-cache-ttl-seconds"),
                "5",
            ),
        ],
        body,
    )
        .into_response()
}

const INDEX_HTML: &str = include_str!("dashboard_assets/index.html");
const APP_CSS: &str = include_str!("dashboard_assets/app.css");
const APP_JS: &str = include_str!("dashboard_assets/app.js");
const MANIFEST: &str = include_str!("dashboard_assets/manifest.webmanifest");

// ── UI overhaul scaffolding (see catchup/UI-PLAN.md) ────────────────────────
// One shared primitives sheet plus one script per page lane. The file list is
// fixed here on purpose: a lane owns its own `pages/<lane>.js` and never has to
// touch this module to ship, and a missing file is a compile error rather than
// a silent 404 in the browser.
const UI_CSS: &str = include_str!("dashboard_assets/ui/ui.css");
const UI_KIT_JS: &str = include_str!("dashboard_assets/ui/kit.js");
const UI_BOOT_JS: &str = include_str!("dashboard_assets/ui/boot.js");
const PAGE_PROVIDERS_JS: &str = include_str!("dashboard_assets/pages/providers.js");
const PAGE_PROXIES_JS: &str = include_str!("dashboard_assets/pages/proxies.js");
const PAGE_QUOTA_JS: &str = include_str!("dashboard_assets/pages/quota.js");
const PAGE_SETTINGS_JS: &str = include_str!("dashboard_assets/pages/settings.js");
const PAGE_COMBOS_JS: &str = include_str!("dashboard_assets/pages/combos.js");
const PAGE_KEYS_JS: &str = include_str!("dashboard_assets/pages/keys.js");
const PAGE_OBSERVABILITY_JS: &str = include_str!("dashboard_assets/pages/observability.js");
const PAGE_SHELL_JS: &str = include_str!("dashboard_assets/pages/shell.js");
const PAGE_HOME_JS: &str = include_str!("dashboard_assets/pages/home.js");

// Vendored, unmodified ESM builds: Preact 11.3.0 (MIT), preact/hooks, htm 3.1.1
// (Apache-2.0). 12.1 + 3.5 + 1.2 KB raw, ~7.2 KB gzipped together. They are
// served as files and resolved by the import map in index.html, so `cargo
// build` remains the only build step.
const VENDOR_PREACT: &str = include_str!("dashboard_assets/vendor/preact.mjs");
const VENDOR_HOOKS: &str = include_str!("dashboard_assets/vendor/hooks.mjs");
const VENDOR_HTM: &str = include_str!("dashboard_assets/vendor/htm.mjs");
const VENDOR_HTM_PREACT: &str = include_str!("dashboard_assets/vendor/preact-htm.js");
const SW_JS: &str = include_str!("dashboard_assets/sw.js");
const ICON_SVG: &str = include_str!("dashboard_assets/icon.svg");
/// Self-hosted Material Symbols Outlined (parity: `@import "material-symbols/outlined.css"`)
const MATERIAL_SYMBOLS_CSS: &str = include_str!("dashboard_assets/fonts/outlined.css");
const MATERIAL_SYMBOLS_WOFF2: &[u8] =
    include_bytes!("dashboard_assets/fonts/material-symbols-outlined.woff2");
static LOCALE_PACKS: [(&str, &str); 1] = [("en", include_str!("dashboard_assets/locales/en.json"))];

const LANGUAGES_JSON: &str = include_str!("dashboard_assets/languages.json");
/// Upstream provider catalog (id/name/alias/icon/color/category/auth flags),
/// extracted from `src/shared/constants/providers/**` of the original.
const PROVIDER_CATALOG: &str = include_str!("dashboard_assets/providers.json");

/// Parsed provider catalog, once. Every catalog surface used to
/// re-parse the embedded 255KB JSON into a Value tree per request;
/// at 16 concurrent dashboard loads that alone was tens of MB of
/// transient allocation. The catalog is embedded and immutable, so
/// sharing the parse is exact.
fn provider_catalog_value() -> &'static serde_json::Value {
    static CATALOG: OnceLock<serde_json::Value> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(PROVIDER_CATALOG).unwrap_or_else(|_| serde_json::json!([]))
    })
}

/// `GET /dashboard` (+ `/` redirect target).
pub async fn index(headers: HeaderMap) -> impl IntoResponse {
    dashboard_shell(&headers)
}

/// The single-page shell. Served for `/dashboard` and every client route.
fn dashboard_shell(headers: &HeaderMap) -> axum::response::Response {
    asset_response(
        headers,
        "text/html; charset=utf-8",
        INDEX_HTML.as_bytes(),
        "no-cache, must-revalidate",
    )
}

/// One embedded asset's precompressed form + validator, computed once.
/// Assets are `&'static`, so the cache key is the body pointer+length and
/// entries never invalidate within a process; a new binary is a new
/// process with new ETags.
struct CachedAsset {
    etag: String,
    gzip: Option<bytes::Bytes>,
    brotli: Option<bytes::Bytes>,
}

fn cached_asset(body: &'static [u8]) -> Arc<CachedAsset> {
    static CACHE: OnceLock<Mutex<HashMap<(usize, usize), Arc<CachedAsset>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (body.as_ptr() as usize, body.len());
    if let Some(hit) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Arc::clone(hit);
    }
    // Compress outside the lock: first hit on the 770KB locale pack takes
    // tens of ms and must not stall other asset requests behind it.
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(body);
    let etag = format!(
        "\"{}\"",
        digest[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let gzip = (body.len() >= 1024)
        .then(|| {
            use std::io::Write as _;
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
            let _ = encoder.write_all(body);
            encoder.finish().ok().map(bytes::Bytes::from)
        })
        .flatten()
        .filter(|gz| gz.len() * 10 < body.len() * 9); // retain only if gzip saves >=10% (font: ~4MB duplicate for 1.6KB)
    let brotli = (body.len() >= 1024)
        .then(|| {
            use std::io::Write as _;
            let mut encoder = brotli::CompressorWriter::new(Vec::new(), 4096, 5, 22);
            let _ = encoder.write_all(body);
            bytes::Bytes::from(encoder.into_inner())
        })
        .filter(|br| br.len() * 10 < body.len() * 9);
    let asset = Arc::new(CachedAsset { etag, gzip, brotli });
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(key)
        .or_insert_with(|| Arc::clone(&asset));
    asset
}

/// `Accept-Encoding` q-value for one coding token (wildcard applies).
fn encoding_q(headers: &HeaderMap, token_name: &str) -> f32 {
    let Some(value) = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
    else {
        return 0.0;
    };
    // Coding tokens are case-insensitive (`GZIP` is gzip), and the
    // qvalue is a number, not one of four spellings of zero.
    let mut token_q: Option<f32> = None;
    let mut star_q: Option<f32> = None;
    for token in value.split(',') {
        let mut parts = token.split(';');
        let name = parts.next().unwrap_or("").trim();
        let q = parts
            .filter_map(|param| {
                let (key, value) = param.trim().split_once('=')?;
                key.trim()
                    .eq_ignore_ascii_case("q")
                    .then(|| value.trim().parse::<f32>().ok())
                    .flatten()
            })
            .next()
            .unwrap_or(1.0);
        if name.eq_ignore_ascii_case(token_name) {
            token_q = Some(q);
        } else if name == "*" {
            star_q = Some(q);
        }
    }
    token_q.or(star_q).unwrap_or(0.0)
}

/// Serve one embedded text asset with a strong ETag (revalidation under
/// `no-cache` becomes a bodyless 304) and the precompressed gzip form
/// when the client accepts it. First dashboard load was ~5.3MB raw; the
/// text assets gzip to roughly a quarter of that. Asset *contents* are
/// untouched — this is purely the serving layer.
fn asset_response(
    headers: &HeaderMap,
    content_type: &'static str,
    body: &'static [u8],
    cache_control: &'static str,
) -> axum::response::Response {
    let cached = cached_asset(body);
    // The gzip and identity forms are different representations, so
    // they get different strong ETags: sharing one let a cache
    // revalidate a gzip body against an identity request (and vice
    // versa) and serve the wrong bytes under a 304.
    let gzip_q = encoding_q(headers, "gzip");
    let br_q = encoding_q(headers, "br");
    let serve_br = br_q > 0.0 && br_q >= gzip_q && cached.brotli.is_some();
    let serve_gzip = !serve_br && gzip_q > 0.0 && cached.gzip.is_some();
    let etag = if serve_br {
        format!("\"{}-br\"", cached.etag.trim_matches('"'))
    } else if serve_gzip {
        format!("\"{}-gzip\"", cached.etag.trim_matches('"'))
    } else {
        cached.etag.clone()
    };
    let mut response = axum::response::Response::new(axum::body::Body::empty());
    let out = response.headers_mut();
    out.insert(header::CONTENT_TYPE, content_type.parse().unwrap());
    out.insert(header::CACHE_CONTROL, cache_control.parse().unwrap());
    out.insert(header::ETAG, etag.parse().unwrap());
    out.insert(header::VARY, "Accept-Encoding".parse().unwrap());
    if let Some(if_none_match) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        let matches = if_none_match.split(',').any(|candidate| {
            let candidate = candidate.trim().trim_start_matches("W/");
            candidate == etag || candidate == "*"
        });
        if matches {
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            return response;
        }
    }
    if serve_br {
        if let Some(brotli) = &cached.brotli {
            out.insert(header::CONTENT_ENCODING, "br".parse().unwrap());
            *response.body_mut() = axum::body::Body::from(brotli.clone());
            return response;
        }
    }
    if serve_gzip {
        if let Some(gzip) = &cached.gzip {
            out.insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
            *response.body_mut() = axum::body::Body::from(gzip.clone());
            return response;
        }
    }
    *response.body_mut() = axum::body::Body::from(body);
    response
}

/// Paths under `/dashboard/` that are real files, not client routes.
///
/// A missing asset must stay a 404 — returning the HTML shell for a typo'd
/// `app.js` would surface as a JS syntax error in the console instead of a
/// clean miss.
fn is_asset_path(path: &str) -> bool {
    path.starts_with("locales/")
        || path.starts_with("fonts/")
        || matches!(
            path.rsplit('/').next().unwrap_or(""),
            "app.css"
                | "app.js"
                | "sw.js"
                | "icon.svg"
                | "manifest.webmanifest"
                | "languages.json"
                | "providers.json"
        )
        || path.contains('.')
}

/// Top-level dashboard sections that exist upstream, mapped to this fork.
///
/// `/dashboard/<section>[/<item>]` returns the shell so the client router can
/// resolve it; anything outside this set is a genuine 404, matching the real
/// page routes upstream's Next.js app exposes.
const DASHBOARD_SECTIONS: &[&str] = &[
    "home",
    "endpoint",
    "endpoints",
    "api-manager",
    // PATH_ALIAS targets in app.js: plausible typed/bookmarked names whose
    // canonical page lives elsewhere (api-keys -> api-manager, usage ->
    // analytics, security -> settings/security). Without these the alias
    // JSON-404s here before the client router can resolve it.
    "api-keys",
    "providers",
    // Proxy pool: /dashboard/proxies renders PAGES.proxies from pages/proxies.js.
    "proxies",
    "models",
    "combos",
    "quota",
    "limits",
    // ITEM_PATH targets: free-tiers and radar are sidebar entries, so their
    // deep links must serve the shell instead of 404ing on refresh.
    "free-tiers",
    "radar",
    "costs",
    "context",
    "compression",
    "cli-code",
    "cli-agents",
    "tools",
    "log-export",
    "analytics",
    "usage",
    "cache",
    "provider-stats",
    "activity",
    "logs",
    "audit",
    "health",
    "runtime",
    "resilience",
    "translator",
    "playground",
    "batch",
    "settings",
    "security",
    // /dashboard/backup: the Backup & Restore page (PAGES.storage in app.js).
    // Without this the client route 404s even though a complete page exists.
    "backup",
    "changelog",
];

/// Whether `path` names a client route the dashboard can render.
fn is_dashboard_route(path: &str) -> bool {
    let section = path.split('/').next().unwrap_or("");
    DASHBOARD_SECTIONS.contains(&section)
}

/// Cache contract for embedded assets (R27-G G7, backend half; Eli's
/// UI half appends the query): an asset URL carrying
/// `?v=<BUILD_ID>` (exact build, exposed as `build_id` next to
/// `version` in the stats payload) is immutable for a year — the
/// shell stays `no-cache`, so a new build's shell references new
/// URLs and stale assets are never reused. Unversioned or
/// wrong-version URLs keep `no-cache` + ETag revalidation, and
/// `sw.js` is never immutable (service workers must update).
fn asset_cache_control(path: &str, query: Option<&str>) -> &'static str {
    if path == "sw.js" {
        return "no-cache";
    }
    let versioned = query.is_some_and(|q| {
        q.split('&').any(|pair| {
            pair.strip_prefix("v=")
                .is_some_and(|v| v == crate::BUILD_ID)
        })
    });
    if versioned {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    }
}

/// Serve dashboard static assets (`/dashboard/{*path}`).
///
/// Unknown sections fall through to the shell so client routes resolve; the
/// client maps `/dashboard/<section>[/<item>]` to the right page, exactly as
/// upstream's Next.js file tree does with `page.tsx` files.
pub async fn asset(
    Path(path): Path<String>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
    headers: HeaderMap,
) -> axum::response::Response {
    let cache_control = asset_cache_control(&path, query.as_deref());
    // The PWA manifest's `start_url`/`scope` are `/dashboard/`, so
    // the trailing-slash path (empty wildcard) must serve the
    // shell with 200 — it used to fall through to the unknown-
    // section branch and 404, breaking install/launch.
    if path.is_empty() {
        return dashboard_shell(&headers);
    }
    if let Some((_, pack)) = LOCALE_PACKS
        .iter()
        .find(|(c, _)| format!("locale:{c}.json") == path || path == format!("locales/{c}.json"))
    {
        return asset_response(&headers, "application/json", pack.as_bytes(), cache_control);
    }
    if path == "fonts/material-symbols-outlined.woff2" {
        // Through asset_response like every other embedded asset:
        // the hand-rolled response carried no ETag, so revalidation
        // could never 304 and the ~4MB font re-downloaded whole.
        return asset_response(
            &headers,
            "font/woff2",
            MATERIAL_SYMBOLS_WOFF2,
            "public, max-age=31536000, immutable",
        );
    }
    let (ctype, body): (&str, &str) = match path.as_str() {
        "app.css" => ("text/css; charset=utf-8", APP_CSS),
        "app.js" => ("application/javascript; charset=utf-8", APP_JS),
        "ui/ui.css" => ("text/css; charset=utf-8", UI_CSS),
        "ui/kit.js" => ("application/javascript; charset=utf-8", UI_KIT_JS),
        "ui/boot.js" => ("application/javascript; charset=utf-8", UI_BOOT_JS),
        "pages/providers.js" => ("application/javascript; charset=utf-8", PAGE_PROVIDERS_JS),
        "pages/proxies.js" => ("application/javascript; charset=utf-8", PAGE_PROXIES_JS),
        "pages/quota.js" => ("application/javascript; charset=utf-8", PAGE_QUOTA_JS),
        "pages/settings.js" => ("application/javascript; charset=utf-8", PAGE_SETTINGS_JS),
        "pages/combos.js" => ("application/javascript; charset=utf-8", PAGE_COMBOS_JS),
        "pages/keys.js" => ("application/javascript; charset=utf-8", PAGE_KEYS_JS),
        "pages/observability.js" => (
            "application/javascript; charset=utf-8",
            PAGE_OBSERVABILITY_JS,
        ),
        "pages/shell.js" => ("application/javascript; charset=utf-8", PAGE_SHELL_JS),
        "pages/home.js" => ("application/javascript; charset=utf-8", PAGE_HOME_JS),
        "vendor/preact.mjs" => ("application/javascript; charset=utf-8", VENDOR_PREACT),
        "vendor/hooks.mjs" => ("application/javascript; charset=utf-8", VENDOR_HOOKS),
        "vendor/htm.mjs" => ("application/javascript; charset=utf-8", VENDOR_HTM),
        "vendor/preact-htm.js" => ("application/javascript; charset=utf-8", VENDOR_HTM_PREACT),
        "fonts/outlined.css" => ("text/css; charset=utf-8", MATERIAL_SYMBOLS_CSS),
        "manifest.webmanifest" => ("application/manifest+json", MANIFEST),
        "sw.js" => ("application/javascript; charset=utf-8", SW_JS),
        "icon.svg" => ("image/svg+xml", ICON_SVG),
        "languages.json" => ("application/json", LANGUAGES_JSON),
        "providers.json" => ("application/json", PROVIDER_CATALOG),
        _ if is_asset_path(&path) => {
            return crate::errors::ApiError::not_found_unknown_route(&path).into();
        }
        // Client routes: `/dashboard/<section>[/<item>]` are real paths.
        // Serve the shell so the JS can resolve the page, same as Next.js
        // serving `page.tsx`. A section we don't know is a true 404.
        _ if is_dashboard_route(&path) => return dashboard_shell(&headers),
        // Unknown non-asset section: shell with 404 status so the
        // client notfound page renders (raw JSON was unreachable UI).
        _ => {
            let mut response = dashboard_shell(&headers);
            // A matching If-None-Match made the shell a bodyless
            // 304; overwriting just the status produced a bodyless
            // 404 carrying the shell ETag, poisoning the cache
            // entry for a route that does not exist. Unknown routes
            // always serve the full shell page as their 404 body,
            // validator-free.
            if response.status() != StatusCode::OK {
                response.headers_mut().remove(header::ETAG);
                *response.body_mut() = axum::body::Body::from(INDEX_HTML);
            }
            *response.status_mut() = StatusCode::NOT_FOUND;
            return response;
        }
    };
    asset_response(&headers, ctype, body.as_bytes(), cache_control)
}

/// `GET /` → dashboard redirect.
pub async fn root_redirect() -> impl IntoResponse {
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, "/dashboard")],
        "",
    )
}

/// Newest ring rows `/v1/stats` aggregates per-route latency over. The ring
/// can be configured far larger; percentiles over an unbounded clone on every
/// dashboard poll would cost more than the answer is worth, so the sample is
/// capped and its size reported (`routes_sampled`) instead of implied total.
const STATS_ROUTE_SAMPLE: usize = 5_000;

/// Newest ring rows one `/v1/logs` query scans for filtering, facet counts
/// and pagination totals. Reported as `scanned`/`scan_truncated` so a total
/// computed over a truncated scan never masquerades as a whole-ring total.
const LOG_SCAN_MAX: usize = 50_000;

/// Distinct values listed per log facet; `distinct` still reports the true
/// count when the list itself is truncated.
const LOG_FACET_LIMIT: usize = 50;

/// Nearest-rank percentile of an ascending-sorted sample; 0 when empty.
fn percentile_ms(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (pct * sorted.len()).div_ceil(100).clamp(1, sorted.len());
    sorted[rank - 1]
}

/// avg/p50/p95/p99/max over one latency sample. `sampled` is the number of
/// rows behind the figures — percentiles without it read as exact.
fn latency_summary(mut latencies: Vec<u64>) -> serde_json::Value {
    latencies.sort_unstable();
    let n = latencies.len() as u64;
    let sum: u64 = latencies.iter().sum();
    serde_json::json!({
        "sampled": n,
        "avg_ms": sum.checked_div(n).unwrap_or(0),
        "p50_ms": percentile_ms(&latencies, 50),
        "p95_ms": percentile_ms(&latencies, 95),
        "p99_ms": percentile_ms(&latencies, 99),
        "max_ms": latencies.last().copied().unwrap_or(0),
    })
}

/// Per-route (endpoint) request/error/latency aggregates over a ring sample,
/// busiest route first. Rows written before `endpoint` existed group under
/// `(unknown)` rather than vanishing or inventing a route.
fn route_latency(entries: &[crate::state::RequestLogEntry]) -> Vec<serde_json::Value> {
    let mut by_route: std::collections::BTreeMap<String, Vec<&crate::state::RequestLogEntry>> =
        std::collections::BTreeMap::new();
    for e in entries {
        // Normalize at read time too: rows logged before write-side
        // templating carry a raw resource id per route, which would
        // otherwise mint one stats row per file/batch/video id.
        let route = if e.endpoint.is_empty() {
            "(unknown)".to_string()
        } else {
            crate::state::route_label(&e.endpoint)
        };
        by_route.entry(route).or_default().push(e);
    }
    let mut routes: Vec<serde_json::Value> = by_route
        .into_iter()
        .map(|(route, rows)| {
            let requests = rows.len() as u64;
            let errors = rows.iter().filter(|e| e.status >= 400).count() as u64;
            let mut lat: Vec<u64> = rows.iter().map(|e| e.latency_ms).collect();
            lat.sort_unstable();
            serde_json::json!({
                "route": route,
                "requests": requests,
                "errors": errors,
                "error_rate": if requests == 0 { 0.0 } else { ((errors as f64 / requests as f64) * 1000.0).round() / 10.0 },
                "avg_latency_ms": lat.iter().sum::<u64>().checked_div(requests).unwrap_or(0),
                "p50_latency_ms": percentile_ms(&lat, 50),
                "p95_latency_ms": percentile_ms(&lat, 95),
                "p99_latency_ms": percentile_ms(&lat, 99),
                "max_latency_ms": lat.last().copied().unwrap_or(0),
                "last_ts_ms": rows.iter().map(|e| e.ts_ms).max().unwrap_or(0),
            })
        })
        .collect();
    routes.sort_by(|a, b| {
        b["requests"]
            .as_u64()
            .cmp(&a["requests"].as_u64())
            .then_with(|| a["route"].as_str().cmp(&b["route"].as_str()))
    });
    routes
}

fn occupancy_pct(entries: usize, capacity: usize) -> f64 {
    if capacity == 0 {
        0.0
    } else {
        ((entries as f64 / capacity as f64) * 1000.0).round() / 10.0
    }
}

/// Model-cooling row counts by kind in one pass:
/// (`model-cooldown`, `account-model-cooldown`, `model-ban`).
/// Rows of any other kind count nowhere, as the three separate
/// `count_kind` filter passes this replaces counted them.
fn model_cooling_kind_counts(
    rows: &[crate::router::circuit::ModelCooldownRow],
) -> (usize, usize, usize) {
    let (mut cooldowns, mut account_cooldowns, mut bans) = (0, 0, 0);
    for row in rows {
        match row.kind {
            "model-cooldown" => cooldowns += 1,
            "account-model-cooldown" => account_cooldowns += 1,
            "model-ban" => bans += 1,
            _ => {}
        }
    }
    (cooldowns, account_cooldowns, bans)
}

/// `GET /v1/stats` — gateway runtime stats (uptime, request counters, RSS)
/// plus honest observability detail: per-route latency percentiles over a
/// labelled ring sample, live circuit rows (cooling connections, open
/// breakers, model cooldowns/bans), and request-log / audit-ring occupancy.
/// Every aggregate names the sample or ring behind it; lifetime counters
/// (`requests`/`failures`) stay distinct from what the rings still retain.
pub async fn stats(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let providers = state.providers_with_keys();
    // One grouped connection scan for every keyed provider's
    // roster count; judging each provider separately rescanned
    // every connection per provider.
    let models: usize = state.model_counts_for_providers(&providers).iter().sum();
    let sample = state.request_log_snapshot(STATS_ROUTE_SAMPLE);
    let ring_capacity = state.request_log_capacity();
    // True ring ends, not the capped latency sample's: when the ring
    // outgrows STATS_ROUTE_SAMPLE the sample's oldest row is younger
    // than the ring's, and reporting it as the ring oldest lies.
    let (ring_entries, ring_oldest, ring_newest) = state.request_log_occupancy();
    let (audit_entries, audit_oldest, audit_newest) = state.audit_occupancy();
    let writer = state.history_stats();
    let labels = state.connection_labels();
    let label = |id: &Option<String>| {
        id.as_ref()
            .map(|id| labels.get(id).cloned().unwrap_or_else(|| id.clone()))
    };
    let tracked = state.circuits.snapshot();
    let cooling = state.circuits.cooldown_snapshot();
    let model_cooling = state.circuits.model_cooldown_snapshot();
    let (model_cooldowns, account_model_cooldowns, model_bans) =
        model_cooling_kind_counts(&model_cooling);
    let circuits = serde_json::json!({
        "tracked_connections": tracked.len(),
        "in_flight": tracked.iter().map(|(_, n, _)| (*n).max(0)).sum::<i64>(),
        "cooling_connections": cooling.len(),
        "open_breakers": cooling.iter().filter(|r| r.breaker_remaining_ms > 0).count(),
        "model_cooldowns": model_cooldowns,
        "account_model_cooldowns": account_model_cooldowns,
        "model_bans": model_bans,
        "cooling": cooling.iter().map(|r| serde_json::json!({
            "provider": r.provider,
            "connection_id": r.connection_id,
            "account_label": label(&r.connection_id),
            "cooldown_remaining_ms": r.cooldown_remaining_ms,
            "breaker_remaining_ms": r.breaker_remaining_ms,
            "backoff_level": r.backoff_level,
            "in_flight": r.in_flight,
        })).collect::<Vec<_>>(),
        "model_cooling": model_cooling.iter().map(|r| serde_json::json!({
            "provider": r.provider,
            "model": r.model,
            "kind": r.kind,
            "connection_id": r.connection_id,
            "account_label": label(&r.connection_id),
            "cooldown_remaining_ms": r.cooldown_remaining_ms,
        })).collect::<Vec<_>>(),
    });
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({
            "pid": std::process::id(),
            "version": crate::VERSION,
            "build_id": crate::BUILD_ID,
            // Counters below are boot-scoped, not lifetime totals;
            // scope is spelled out in `counters_scope` below.
            "open_fds": std::fs::read_dir("/proc/self/fd").map(|entries| entries.count()).ok(),
            "uptime_s": state.started_at.elapsed().as_secs(),
            "requests": state.request_log_total.load(std::sync::atomic::Ordering::Relaxed),
            "failures": state.request_log_failures.load(std::sync::atomic::Ordering::Relaxed),
            "providers_with_keys": providers.len(),
            "routableProviders": providers.len(),
            "providerModelPairs": models,
            "catalogModelIds": crate::model_catalog::model_count(),
            "providers_with_keys_scope": "routable providers: keyed, OAuth, local/base-url connections, and the keyless OpenCode free lane (hasKey stays false for keyless rows in /v1/providers)",
            "models": models,
            "models_scope": "sum of per-provider model rosters over routable providers (provider/model pairs; excludes auto/* combos, so it differs from the /v1/models list length by design)",
            "catalog_models": crate::model_catalog::model_count(),
            "catalog_models_scope": "distinct model ids in the models.dev catalog index",
            "counters_scope": "since process start (restart resets requests/failures)",
            "memory_kb": read_self_rss_kb(),
            "latency": latency_summary(sample.iter().map(|e| e.latency_ms).collect()),
            "routes": route_latency(&sample),
            "routes_sampled": sample.len(),
            "routes_sample_limit": STATS_ROUTE_SAMPLE,
            "request_log": {
                "entries": ring_entries,
                "capacity": ring_capacity,
                "occupancy_pct": occupancy_pct(ring_entries, ring_capacity),
                "oldest_ts_ms": ring_oldest,
                "newest_ts_ms": ring_newest,
            },
            "history_writer": {
                "backend": writer.backend,
                "written": writer.written,
                "dropped": writer.dropped,
                "pruned": writer.pruned,
                "retention_days": writer.retention_days,
                "healthy": writer.backend != "disabled",
                "degraded": writer.backend == "jsonl" || writer.dropped > 0,
            },
            "audit": {
                "entries": audit_entries,
                "capacity": crate::state::AUDIT_LOG_CAPACITY,
                "occupancy_pct": occupancy_pct(audit_entries, crate::state::AUDIT_LOG_CAPACITY),
                "oldest_ts_ms": audit_oldest,
                "newest_ts_ms": audit_newest,
            },
            "circuits": circuits,
        })),
    )
        .into_response()
}

/// `GET /v1/logs` — recent request log ring buffer, newest first.
///
/// Pagination: `limit` (default 100, max 1000) plus either `cursor`
/// (keyset: pass the previous response's `next_cursor`; page cost is
/// independent of depth) or legacy `offset` (default 0) over the
/// *filtered* set. The response reports `total` matched, `returned`,
/// `has_more`, `next_cursor` (null on the last page; always present
/// so offset callers can switch) and `next_offset` (offset mode
/// only, null in cursor mode / on the last page). An unparseable
/// `cursor` is a 400. Filters (AND across facets, OR within a
/// comma-separated facet): `provider`, `combo`, `endpoint`,
/// `account`, `requester`/`api_key` (API-key display name), `status`,
/// `class` (2/4/5…), `model_exact` (exact routed-or-asked model),
/// `model` (substring of the asked or routed model), `q` (every
/// whitespace token substring-matches model/routed/provider/combo/
/// account/requester/endpoint/status), `errors`, `stream`,
/// `since_ms`, `until_ms`, `min_latency_ms`. `facets` counts
/// provider/combo/endpoint/status-class/stream/model/account/
/// api_key exclude-own-dimension over the whole matched set (before
/// pagination), each as `{values: [{value, count}], distinct,
/// matched}` capped at `facet_limit` values (default
/// [`LOG_FACET_LIMIT`], max 500); `facet_q` substring-filters facet
/// *values* before the cap (so values past the top 50 are findable),
/// optionally scoped to one dimension with `facet_dim`; `matched`
/// counts values passing `facet_q`, `distinct` is the dimension's
/// true distinct count. `scanned`/`ring_entries`/`scan_truncated`
/// state exactly which slice of the ring the totals describe. The
/// legacy `{logs: [...]}` shape is preserved; everything else is
/// additive.
pub async fn logs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let q = Query::from_uri(&uri);
    if let Some(e) = q.invalid_filter() {
        return e.into();
    }
    let limit: usize = q.parse("limit").unwrap_or(100).clamp(1, 1000);
    let offset: usize = q.parse("offset").unwrap_or(0);
    let cursor_raw = q
        .get("cursor")
        .filter(|c| !c.is_empty())
        .map(str::to_string);
    let cursor = match &cursor_raw {
        Some(raw) => match crate::history::LogCursor::decode(raw) {
            Some(cursor) => Some(cursor),
            None => return crate::errors::ApiError::new(400, "invalid cursor").into(),
        },
        None => None,
    };
    let ring_entries = state.request_log_len();
    let ring_capacity = state.request_log_capacity();
    // Cursor mode fetches one probe row past the page to answer
    // has_more; offset mode keeps the legacy offset+limit fetch.
    // SQL facet scan over a large imported history must not block a
    // tokio worker (live tail polls this every 3s).
    let fetch = if cursor.is_some() {
        limit + 1
    } else {
        offset.saturating_add(limit)
    };
    let merged =
        match tokio::task::spawn_blocking(move || merged_logs(&state, &q, fetch, cursor.as_ref()))
            .await
        {
            Ok(merged) => merged,
            Err(e) => {
                return crate::errors::ApiError::new(500, format!("logs query failed: {e}")).into();
            }
        };
    let total = merged.total;
    let (page, has_more, next_offset) = if cursor_raw.is_some() {
        let has_more = merged.rows.len() > limit;
        let page: Vec<_> = merged.rows.into_iter().take(limit).collect();
        (page, has_more, None)
    } else {
        let page: Vec<_> = merged.rows.into_iter().skip(offset).take(limit).collect();
        let has_more = offset.saturating_add(page.len()) < total;
        let next_offset = if has_more {
            Some(offset + page.len())
        } else {
            None
        };
        (page, has_more, next_offset)
    };
    let returned = page.len();
    let next_cursor = if has_more {
        page.last().map(|e| {
            crate::history::LogCursor {
                ts_ms: e.ts_ms,
                id: e.id.clone(),
            }
            .encode()
        })
    } else {
        None
    };
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({
            "logs": page,
            "total": total,
            "returned": returned,
            "offset": if cursor_raw.is_some() { 0 } else { offset },
            "limit": limit,
            "cursor": cursor_raw,
            "has_more": has_more,
            "next_offset": next_offset,
            "next_cursor": next_cursor,
            "facets": merged.facets,
            "scanned": merged.scanned,
            "ring_entries": ring_entries,
            "ring_capacity": ring_capacity,
            "ring_matched": merged.ring_matched,
            "durable_total": merged.durable_total,
            "durable_available": merged.durable_available,
            "source": if merged.durable_available { "ring+durable" } else { "ring" },
            "scan_truncated": ring_entries > merged.scanned,
        })),
    )
        .into_response()
}

/// Parsed `?a=b` query helper shared by the dashboard endpoints.
pub struct Query(std::collections::HashMap<String, String>);

impl Query {
    pub fn from_uri(uri: &axum::http::Uri) -> Self {
        let mut m = std::collections::HashMap::new();
        if let Some(q) = uri.query() {
            for kv in q.split('&') {
                if let Some((k, v)) = kv.split_once('=') {
                    m.insert(k.to_string(), crate::percent_decode(v, true));
                }
            }
        }
        Self(m)
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.0.get(k).map(String::as_str)
    }
    pub fn parse<T: std::str::FromStr>(&self, k: &str) -> Option<T> {
        self.get(k).and_then(|v| v.parse().ok())
    }
    /// A present-but-unparseable filter must 400, not silently widen
    /// to unfiltered: the operator believes they filtered. Checks the
    /// numeric/boolean/format keys these endpoints understand.
    pub fn invalid_filter(&self) -> Option<crate::errors::ApiError> {
        for key in ["limit", "offset", "days", "since_ms", "facet_limit"] {
            if let Some(v) = self.get(key) {
                if !v.is_empty() && v.parse::<u64>().is_err() {
                    return Some(crate::errors::ApiError::invalid_param(
                        key,
                        format!("query parameter '{key}' must be a non-negative integer"),
                    ));
                }
            }
        }
        for v in self.list("status") {
            if v.parse::<u16>().is_err() {
                return Some(crate::errors::ApiError::invalid_param(
                    "status",
                    "query parameter 'status' must be comma-separated HTTP status codes",
                ));
            }
        }
        if let Some(v) = self.get("ok") {
            if !matches!(v, "true" | "false" | "1" | "0") {
                return Some(crate::errors::ApiError::invalid_param(
                    "ok",
                    "query parameter 'ok' must be true or false",
                ));
            }
        }
        if let Some(v) = self.get("format") {
            if !matches!(v, "csv" | "json") {
                return Some(crate::errors::ApiError::invalid_param(
                    "format",
                    "query parameter 'format' must be csv or json",
                ));
            }
        }
        None
    }
    pub fn has(&self, k: &str) -> bool {
        self.0
            .get(k)
            .map(|v| v != "false" && v != "0")
            .unwrap_or(false)
    }
    /// Comma-separated facet values (`provider=a,b`): trimmed, empties
    /// dropped, so a single legacy value parses as a one-element list.
    pub fn list(&self, k: &str) -> Vec<&str> {
        self.get(k)
            .map(|v| {
                v.split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn list_parse<T: std::str::FromStr>(&self, k: &str) -> Vec<T> {
        self.list(k)
            .into_iter()
            .filter_map(|v| v.parse().ok())
            .collect()
    }
}

/// Does this log entry belong to this combo?
///
/// `combo` is authoritative when the writer set `combo_known` — including its
/// absence, which says plainly "this was a plain provider/model request". The
/// model-based fallback exists only for rows written before that field, and
/// running it on fresh rows credited plain traffic to every combo that names
/// the model (a zero-traffic combo reported 100% success off someone else's
/// request).
pub(crate) fn combo_hit(
    entry: &crate::state::RequestLogEntry,
    name: &str,
    providers: &[String],
    models: &[String],
) -> bool {
    if entry.combo_known {
        entry.combo.as_deref() == Some(name)
    } else {
        entry.model == name
            || models.iter().any(|m| *m == entry.model)
            || providers
                .iter()
                .any(|p| entry.model == *p || entry.model.starts_with(&format!("{p}/")))
    }
}

/// Legacy (`combo_known == false`) rows grouped by the combos
/// [`combo_hit`] would credit them to, indexed once per call.
///
/// Combo health prefiltered the ring to legacy rows, then still
/// rescanned every one of them inside every combo's loop
/// (combos x legacy rows, each step walking that combo's
/// providers/models). Inverting the match pays one index build
/// over the combo definitions plus one pass over the legacy rows:
/// a row hits a combo exactly when its model equals the combo
/// name, a declared model, or a provider (exact index), or when
/// a provider is the row model's prefix up to a `/` — every such
/// prefix is a slash-prefix of the model, including the empty
/// prefix of a model starting with `/` and slash-bearing
/// providers (`a/b` for `a/b/c`). A row matching one combo
/// several ways is credited once, and each combo's rows keep
/// their original ring order, so the per-model tallies built
/// from them are unchanged. Rows with `combo_known` set are not
/// legacy rows and are never grouped here; the cumulative
/// counters already carry them.
fn legacy_entries_by_combo<'a>(
    legacy: &[&'a crate::state::RequestLogEntry],
    combos: &[(&str, &[String], &[String])],
) -> Vec<Vec<&'a crate::state::RequestLogEntry>> {
    let mut exact: std::collections::HashMap<&str, Vec<usize>> = std::collections::HashMap::new();
    let mut provider_prefix: std::collections::HashMap<&str, Vec<usize>> =
        std::collections::HashMap::new();
    for (idx, (name, providers, models)) in combos.iter().enumerate() {
        exact.entry(name).or_default().push(idx);
        for model in *models {
            exact.entry(model.as_str()).or_default().push(idx);
        }
        for provider in *providers {
            exact.entry(provider.as_str()).or_default().push(idx);
            provider_prefix
                .entry(provider.as_str())
                .or_default()
                .push(idx);
        }
    }
    let mut grouped: Vec<Vec<&crate::state::RequestLogEntry>> = vec![Vec::new(); combos.len()];
    // Stamp per row instead of a contains-scan: many combos can
    // share one provider, and deduping their hits must stay
    // linear in the hits actually credited.
    let mut credited: Vec<u64> = vec![0; combos.len()];
    for (row, entry) in legacy.iter().enumerate() {
        if entry.combo_known {
            continue;
        }
        let stamp = row as u64 + 1;
        let mut credit = |idx: usize, grouped: &mut Vec<Vec<&'a crate::state::RequestLogEntry>>| {
            if credited[idx] != stamp {
                credited[idx] = stamp;
                grouped[idx].push(*entry);
            }
        };
        if let Some(idxs) = exact.get(entry.model.as_str()) {
            for &idx in idxs {
                credit(idx, &mut grouped);
            }
        }
        for (slash, ch) in entry.model.char_indices() {
            if ch != '/' {
                continue;
            }
            if let Some(idxs) = provider_prefix.get(&entry.model[..slash]) {
                for &idx in idxs {
                    credit(idx, &mut grouped);
                }
            }
        }
    }
    grouped
}

/// Parsed `/v1/logs` filters, evaluated against ring rows. Mirrors
/// the SQL predicates in `history::log_filter_clauses` exactly (AND
/// across facets, OR within a comma-separated facet) so the ring and
/// durable halves describe one set. Parsed once per query: the old
/// per-row, per-dimension re-parse made facet counting 5 passes of
/// list splitting over the ring scan.
struct LogPredicates {
    providers: Vec<String>,
    combos: Vec<String>,
    endpoints: Vec<String>,
    accounts: Vec<String>,
    requesters: Vec<String>,
    models_exact: Vec<String>,
    model: Option<String>,
    /// `q` tokens (token-AND), or the whole phrase when a token is
    /// under 3 chars and the durable half falls back to `instr`.
    q_tokens: Vec<String>,
    q_phrase: Option<String>,
    statuses: Vec<u16>,
    classes: Vec<u16>,
    errors: bool,
    stream: Option<bool>,
    since_ms: Option<u128>,
    until_ms: Option<u128>,
    min_latency_ms: Option<u64>,
}

impl LogPredicates {
    fn from_query(q: &Query) -> Self {
        let owned = |k: &str| {
            q.list(k)
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        let mut requesters = owned("requester");
        requesters.extend(owned("api_key"));
        let text = q
            .get("q")
            .filter(|t| !t.trim().is_empty())
            .map(|t| t.trim().to_lowercase());
        let tokens: Vec<String> = text
            .as_deref()
            .map(|t| t.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default();
        let short_token = tokens.iter().any(|t| t.chars().count() < 3);
        Self {
            providers: owned("provider"),
            combos: owned("combo"),
            endpoints: owned("endpoint"),
            accounts: owned("account"),
            requesters,
            models_exact: owned("model_exact"),
            model: q
                .get("model")
                .filter(|m| !m.is_empty())
                .map(str::to_lowercase),
            q_tokens: if short_token { Vec::new() } else { tokens },
            q_phrase: if short_token { text } else { None },
            statuses: q.list_parse("status"),
            classes: q.list_parse("class"),
            errors: q.has("errors"),
            stream: q.get("stream").map(|v| v == "true" || v == "1"),
            since_ms: q.parse("since_ms"),
            until_ms: q.parse("until_ms"),
            min_latency_ms: q.parse("min_latency_ms"),
        }
    }

    /// One facet dimension's own predicates. Absent-value buckets
    /// ((unrouted)/(none)/(unknown)/(no key)) are filterable: they
    /// match rows with no value recorded, the same rows the facet
    /// counts under that label.
    fn dim_ok(&self, e: &crate::state::RequestLogEntry, dim: &str) -> bool {
        let bucket_match = |value: Option<&str>, bucket: &str, wanted: &[String]| {
            wanted.is_empty()
                || match value {
                    Some(v) if !v.is_empty() => wanted.iter().any(|w| w == v),
                    _ => wanted.iter().any(|w| w == bucket),
                }
        };
        match dim {
            "provider" => bucket_match(e.provider.as_deref(), "(unrouted)", &self.providers),
            // Filter by combo *server-side*: filtering here scans
            // the full ring first, so a low-traffic combo's rows
            // are not pushed out of a newest-N window by unrelated
            // traffic.
            "combo" => bucket_match(e.combo.as_deref(), "(none)", &self.combos),
            "endpoint" => {
                // Legacy rows carry raw resource ids; the facet
                // label is templated, so matching must be too.
                let label = crate::state::route_label(&e.endpoint);
                bucket_match(Some(label.as_str()), "(unknown)", &self.endpoints)
            }
            "status_class" => {
                (self.statuses.is_empty() || self.statuses.contains(&e.status))
                    && (self.classes.is_empty() || self.classes.contains(&(e.status / 100)))
                    && (!self.errors || e.status >= 400)
            }
            "stream" => self.stream.is_none_or(|stream| e.stream == stream),
            "model" => {
                let label = crate::state::model_label(
                    e.routed_model
                        .as_deref()
                        .filter(|v| !v.is_empty())
                        .unwrap_or(e.model.as_str()),
                );
                bucket_match(Some(label.as_str()), "(none)", &self.models_exact)
            }
            "account" => bucket_match(e.account.as_deref(), "(none)", &self.accounts),
            "api_key" => bucket_match(e.requester.as_deref(), "(no key)", &self.requesters),
            _ => true,
        }
    }

    /// Predicates no facet dimension owns (search, time, latency):
    /// they apply to the matched set and to every facet alike.
    fn non_dim_ok(&self, e: &crate::state::RequestLogEntry) -> bool {
        if let Some(model) = &self.model {
            // A combo request logs the combo name as `model` and the
            // concrete model that served as `routed_model`;
            // searching for either must find the row.
            if !e.model.to_lowercase().contains(model)
                && !e
                    .routed_model
                    .as_deref()
                    .is_some_and(|r| r.to_lowercase().contains(model))
            {
                return false;
            }
        }
        if !self.q_tokens.is_empty() || self.q_phrase.is_some() {
            let haystack = [
                e.model.as_str(),
                e.routed_model.as_deref().unwrap_or(""),
                e.provider.as_deref().unwrap_or(""),
                e.combo.as_deref().unwrap_or(""),
                e.account.as_deref().unwrap_or(""),
                e.requester.as_deref().unwrap_or(""),
                e.endpoint.as_str(),
            ]
            .join(" ")
            .to_lowercase();
            let hit = |term: &str| haystack.contains(term) || e.status.to_string() == term;
            if let Some(phrase) = &self.q_phrase {
                if !hit(phrase) {
                    return false;
                }
            } else if !self.q_tokens.iter().all(|t| hit(t)) {
                return false;
            }
        }
        if let Some(since) = self.since_ms {
            if e.ts_ms < since {
                return false;
            }
        }
        if let Some(until) = self.until_ms {
            if e.ts_ms > until {
                return false;
            }
        }
        if let Some(min_latency) = self.min_latency_ms {
            if e.latency_ms < min_latency {
                return false;
            }
        }
        true
    }

    fn matches(&self, e: &crate::state::RequestLogEntry) -> bool {
        self.non_dim_ok(e)
            && crate::history::LOG_FACET_DIMS
                .iter()
                .all(|dim| self.dim_ok(e, dim))
    }
}

/// Apply the request-log filters, newest first, capped at `limit`.
/// Export path; `/v1/logs` pages through [`logs_page`] instead so
/// its totals cover the matched set.
fn filter_logs(
    entries: &[crate::state::RequestLogEntry],
    q: &Query,
    limit: usize,
) -> Vec<crate::state::RequestLogEntry> {
    let predicates = LogPredicates::from_query(q);
    entries
        .iter()
        .filter(|e| predicates.matches(e))
        .take(limit)
        .cloned()
        .collect()
}

/// One row's bucket label for a facet dimension. Absent dimensions
/// get explicit buckets — `(unrouted)`, `(none)`, `(unknown)`,
/// `(no key)` — so counts sum to the set size instead of silently
/// dropping rows.
fn facet_dim_value(e: &crate::state::RequestLogEntry, dim: &str) -> String {
    match dim {
        "provider" => e
            .provider
            .clone()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "(unrouted)".into()),
        "combo" => e
            .combo
            .clone()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "(none)".into()),
        "endpoint" => {
            if e.endpoint.is_empty() {
                "(unknown)".into()
            } else {
                crate::state::route_label(&e.endpoint)
            }
        }
        "status_class" => format!("{}xx", e.status / 100),
        "model" => e
            .routed_model
            .clone()
            .filter(|v| !v.is_empty())
            .or_else(|| Some(e.model.clone()).filter(|v| !v.is_empty()))
            .map(|v| crate::state::model_label(&v))
            .unwrap_or_else(|| "(none)".into()),
        "account" => e
            .account
            .clone()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "(none)".into()),
        "api_key" => e
            .requester
            .clone()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "(no key)".into()),
        _ => {
            if e.stream {
                "true".into()
            } else {
                "false".into()
            }
        }
    }
}

type FacetMaps = Vec<(&'static str, std::collections::HashMap<String, u64>)>;

/// Exclude-own-dimension facet counts over ring rows in ONE pass:
/// each dimension counts the rows matching every filter *except its
/// own* (failing no dimension other than itself), so selecting
/// provider=alpha still shows beta's count under the remaining
/// filters instead of collapsing the facet to alpha.
fn facet_maps_excluding(
    entries: &[crate::state::RequestLogEntry],
    predicates: &LogPredicates,
) -> FacetMaps {
    let mut maps: FacetMaps = crate::history::LOG_FACET_DIMS
        .into_iter()
        .map(|dim| (dim, std::collections::HashMap::new()))
        .collect();
    for e in entries.iter().filter(|e| predicates.non_dim_ok(e)) {
        let fails: Vec<bool> = crate::history::LOG_FACET_DIMS
            .iter()
            .map(|dim| !predicates.dim_ok(e, dim))
            .collect();
        let fail_count = fails.iter().filter(|f| **f).count();
        if fail_count > 1 {
            continue;
        }
        for (i, (dim, map)) in maps.iter_mut().enumerate() {
            if fail_count == 0 || fails[i] {
                *map.entry(facet_dim_value(e, dim)).or_default() += 1;
            }
        }
    }
    maps
}

/// Filter, count, facet and page the ring: `(page, total_matched,
/// facets)`. An offset past the end is an empty page with the true
/// total, never an error or a wrapped first page.
fn logs_page(
    entries: &[crate::state::RequestLogEntry],
    q: &Query,
    offset: usize,
    limit: usize,
) -> (Vec<crate::state::RequestLogEntry>, usize, serde_json::Value) {
    let predicates = LogPredicates::from_query(q);
    let matched: Vec<&crate::state::RequestLogEntry> =
        entries.iter().filter(|e| predicates.matches(e)).collect();
    let total = matched.len();
    let facets = facet_json(facet_maps_excluding(entries, &predicates), q);
    let page = matched
        .into_iter()
        .skip(offset)
        .take(limit)
        .cloned()
        .collect();
    (page, total, facets)
}

fn log_filter(q: &Query) -> crate::history::LogFilter {
    let owned = |k: &str| {
        q.list(k)
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let mut requesters = owned("requester");
    requesters.extend(owned("api_key"));
    crate::history::LogFilter {
        providers: owned("provider"),
        combos: owned("combo"),
        endpoints: owned("endpoint"),
        accounts: owned("account"),
        requesters,
        models_exact: owned("model_exact"),
        model: q
            .get("model")
            .filter(|m| !m.is_empty())
            .map(str::to_lowercase),
        q: q.get("q")
            .filter(|t| !t.trim().is_empty())
            .map(|t| t.trim().to_lowercase()),
        statuses: q.list_parse("status"),
        classes: q.list_parse("class"),
        errors_only: q.has("errors"),
        stream: q.get("stream").map(|v| v == "true" || v == "1"),
        since_ms: q.parse("since_ms"),
        until_ms: q.parse("until_ms"),
        min_latency_ms: q.parse("min_latency_ms"),
    }
}

/// Facet maps as wire JSON. `facet_q` substring-filters values
/// *before* the `facet_limit` cap (default [`LOG_FACET_LIMIT`], max
/// 500), so a value ranked past the cap is still findable by name;
/// `facet_dim` scopes the search to one dimension. `distinct` is
/// the dimension's true distinct count, `matched` the count passing
/// `facet_q` (equal to `distinct` without a search).
fn facet_json(maps: FacetMaps, q: &Query) -> serde_json::Value {
    let facet_q = q
        .get("facet_q")
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty());
    let facet_dim = q.get("facet_dim").filter(|d| !d.is_empty());
    let facet_limit: usize = q
        .parse("facet_limit")
        .unwrap_or(LOG_FACET_LIMIT)
        .clamp(1, 500);
    let mut out = serde_json::Map::new();
    for (dim, map) in maps {
        let distinct = map.values().filter(|c| **c > 0).count();
        let mut rows: Vec<(String, u64)> = map.into_iter().filter(|(_, c)| *c > 0).collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let search = facet_q
            .as_deref()
            .filter(|_| facet_dim.is_none_or(|d| d == dim));
        let matched = match search {
            Some(term) => rows
                .iter()
                .filter(|(value, _)| value.to_lowercase().contains(term))
                .count(),
            None => distinct,
        };
        out.insert(
            dim.to_string(),
            serde_json::json!({
                "values": rows.into_iter()
                    .filter(|(value, _)| {
                        search.is_none_or(|term| value.to_lowercase().contains(term))
                    })
                    .take(facet_limit)
                    .map(|(value, count)| serde_json::json!({ "value": value, "count": count }))
                    .collect::<Vec<_>>(),
                "distinct": distinct,
                "matched": matched,
            }),
        );
    }
    serde_json::Value::Object(out)
}

struct MergedLogs {
    rows: Vec<crate::state::RequestLogEntry>,
    total: usize,
    facets: serde_json::Value,
    scanned: usize,
    ring_matched: usize,
    durable_total: usize,
    durable_available: bool,
}

/// Ring + durable history as one matched set, newest first, capped at
/// `fetch` candidate rows strictly after `cursor` when given.
/// Totals/facets cover the whole matched set regardless of cursor:
/// ring counts in memory (bounded scan), durable counts in SQL —
/// never a full-history load into the gateway.
fn merged_logs(
    state: &AppState,
    q: &Query,
    fetch: usize,
    cursor: Option<&crate::history::LogCursor>,
) -> MergedLogs {
    let ring = state.request_log_snapshot(LOG_SCAN_MAX);
    let scanned = ring.len();
    let predicates = LogPredicates::from_query(q);
    let ring_matched: Vec<crate::state::RequestLogEntry> = ring
        .iter()
        .filter(|e| predicates.matches(e))
        .cloned()
        .collect();
    let ring_count = ring_matched.len();
    // Candidate rows are the matched set after the cursor; counts
    // above stay whole-set. Each source contributes at most `fetch`
    // candidates, so a cursor page never materialises the prefix.
    let ring_candidates: Vec<crate::state::RequestLogEntry> = ring_matched
        .into_iter()
        .filter(|e| cursor.is_none_or(|c| c.is_after(e.ts_ms, &e.id)))
        .collect();
    if q.get("source") == Some("ring") {
        let facets = facet_json(facet_maps_excluding(&ring, &predicates), q);
        return MergedLogs {
            rows: ring_candidates.into_iter().take(fetch).collect(),
            total: ring_count,
            facets,
            scanned,
            ring_matched: ring_count,
            durable_total: 0,
            durable_available: false,
        };
    }
    // Durable rows at/before the oldest ring row partition the set: newer
    // durable rows are the ring's own flushed copies. Same-millisecond
    // boundary twins are deduped by stable row id (serialised-shape
    // multiset as the legacy fallback for id-less rows).
    let cutoff = ring.last().map(|e| e.ts_ms);
    let mut twins: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    if let Some(cutoff) = cutoff {
        for e in ring.iter().filter(|e| e.ts_ms == cutoff) {
            if let Ok(key) = serde_json::to_string(e) {
                *twins.entry(key).or_default() += 1;
            }
        }
    }
    let boundary = twins.values().sum::<usize>();
    let Some(durable) = state.history_logs_page(
        &log_filter(q),
        cutoff,
        fetch.saturating_add(boundary),
        cursor,
    ) else {
        let facets = facet_json(facet_maps_excluding(&ring, &predicates), q);
        return MergedLogs {
            rows: ring_candidates.into_iter().take(fetch).collect(),
            total: ring_count,
            facets,
            scanned,
            ring_matched: ring_count,
            durable_total: 0,
            durable_available: false,
        };
    };
    // Identify matched boundary twins exactly with one indexed query on
    // the boundary millisecond, so total/facets subtract precisely the
    // rows the ring already counts — even when the page never reaches
    // the boundary.
    let mut dup_rows: Vec<crate::state::RequestLogEntry> = Vec::new();
    if let Some(cutoff) = cutoff {
        let mut boundary_filter = log_filter(q);
        boundary_filter.since_ms = Some(boundary_filter.since_ms.map_or(cutoff, |s| s.max(cutoff)));
        boundary_filter.until_ms = Some(boundary_filter.until_ms.map_or(cutoff, |u| u.min(cutoff)));
        if let Some(boundary_rows) =
            state.history_logs_rows(&boundary_filter, Some(cutoff), boundary)
        {
            for record in &boundary_rows {
                let entry = record.to_entry();
                let is_twin = serde_json::to_string(&entry)
                    .ok()
                    .and_then(|key| twins.get_mut(&key))
                    .is_some_and(|count| {
                        if *count > 0 {
                            *count -= 1;
                            true
                        } else {
                            false
                        }
                    });
                if is_twin {
                    dup_rows.push(entry);
                }
            }
        }
    }
    // Every boundary ring row that also exists durably, identified by
    // stable id — including rows the full filter excludes, whose
    // exclude-own-dimension facet would otherwise double-count them
    // (ring copy + durable copy). Serialised twins join for id-less
    // legacy rows.
    let boundary_ring: Vec<crate::state::RequestLogEntry> = match cutoff {
        Some(cutoff) => ring.iter().filter(|e| e.ts_ms == cutoff).cloned().collect(),
        None => Vec::new(),
    };
    let boundary_ids: Vec<String> = boundary_ring
        .iter()
        .map(|e| e.id.clone())
        .filter(|id| !id.is_empty())
        .collect();
    let existing = state.existing_log_ids(&boundary_ids);
    let mut dup_boundary: Vec<crate::state::RequestLogEntry> = boundary_ring
        .into_iter()
        .filter(|e| existing.contains(&e.id))
        .collect();
    for e in &dup_rows {
        if e.id.is_empty() || !existing.contains(&e.id) {
            dup_boundary.push(e.clone());
        }
    }
    let dup_full: Vec<crate::state::RequestLogEntry> = dup_boundary
        .iter()
        .filter(|e| predicates.matches(e))
        .cloned()
        .collect();
    let dup_total = dup_full.len();
    let dup_ids: std::collections::HashSet<&str> = dup_full
        .iter()
        .map(|e| e.id.as_str())
        .filter(|id| !id.is_empty())
        .collect();
    let mut dup_keys: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for e in &dup_full {
        if let Ok(key) = serde_json::to_string(e) {
            *dup_keys.entry(key).or_default() += 1;
        }
    }
    let mut durable_rows: Vec<crate::state::RequestLogEntry> = Vec::new();
    for record in &durable.rows {
        let entry = record.to_entry();
        let is_dup = cutoff.is_some_and(|c| entry.ts_ms == c)
            && (dup_ids.contains(entry.id.as_str())
                || serde_json::to_string(&entry)
                    .ok()
                    .and_then(|key| dup_keys.get_mut(&key))
                    .is_some_and(|count| {
                        if *count > 0 {
                            *count -= 1;
                            true
                        } else {
                            false
                        }
                    }));
        if !is_dup {
            durable_rows.push(entry);
        }
    }
    let durable_total = durable.total.saturating_sub(dup_total);
    let mut maps: FacetMaps = durable
        .facets
        .iter()
        .map(|(dim, values)| (*dim, values.clone()))
        .map(|(dim, values)| (dim, values.into_iter().collect()))
        .collect();
    let add_maps = |maps: &mut FacetMaps, other: FacetMaps, sign: i64| {
        for (dim, values) in other {
            if let Some((_, map)) = maps.iter_mut().find(|(d, _)| *d == dim) {
                for (value, count) in values {
                    let slot = map.entry(value).or_default();
                    *slot = slot.saturating_add_signed(sign * count as i64);
                }
            }
        }
    };
    // Durable facets are already exclude-own-dimension; add the ring's
    // exclude-own counts and subtract the boundary twins each
    // dimension's exclude set double-counts.
    add_maps(&mut maps, facet_maps_excluding(&ring, &predicates), 1);
    add_maps(
        &mut maps,
        facet_maps_excluding(&dup_boundary, &predicates),
        -1,
    );
    let mut rows = ring_candidates;
    rows.extend(durable_rows);
    rows.sort_by(|a, b| b.ts_ms.cmp(&a.ts_ms).then_with(|| b.id.cmp(&a.id)));
    rows.truncate(fetch);
    MergedLogs {
        rows,
        total: ring_count + durable_total,
        facets: facet_json(maps, q),
        scanned,
        ring_matched: ring_count,
        durable_total,
        durable_available: true,
    }
}

/// `GET /v1/logs/export?format=csv|json[&provider=&model=&errors=]`
pub async fn logs_export(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let q = Query::from_uri(&uri);
    if let Some(e) = q.invalid_filter() {
        return e.into();
    }
    let limit = q.parse("limit").unwrap_or(1000).min(10_000);
    // Same merged ring+durable set as `/v1/logs` (SQL-filtered, capped at
    // the export limit — no whole-history load). `days` from the UI maps
    // to a since bound when the caller did not give one explicitly.
    let mut q = q;
    if q.get("since_ms").is_none() {
        if let Some(days) = q.parse::<u64>("days") {
            let since = crate::server::security::now_ms()
                .saturating_sub(days.clamp(1, 365) as u128 * 86_400_000);
            q.0.insert("since_ms".into(), since.to_string());
        }
    }
    let format = q.get("format").unwrap_or("json").to_string();
    let rows = match tokio::task::spawn_blocking(move || merged_logs(&state, &q, limit, None).rows)
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "logs export failed");
            return crate::errors::ApiError::new(500, "logs export failed").into();
        }
    };
    if format == "csv" {
        let mut out = String::from(
            "id,request_id,ts_ms,model,combo,routed_model,provider,status,latency_ms,prompt_tokens,completion_tokens,tokens_saved,compressed,stream,is_fallback\n",
        );
        for r in &rows {
            out.push_str(&format!(
                "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
                csv_cell(&r.id),
                csv_cell(&r.request_id),
                r.ts_ms,
                csv_cell(&r.model),
                csv_cell(r.combo.as_deref().unwrap_or("")),
                csv_cell(r.routed_model.as_deref().unwrap_or("")),
                csv_cell(r.provider.as_deref().unwrap_or("")),
                r.status,
                r.latency_ms,
                r.prompt_tokens,
                r.completion_tokens,
                r.tokens_saved,
                r.compressed,
                r.stream,
                r.is_fallback
                    .map_or("", |v| if v { "true" } else { "false" })
            ));
        }
        return (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"omniroute-requests.csv\"",
                ),
            ],
            out,
        )
            .into_response();
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".into()),
    )
        .into_response()
}

fn csv_cell(s: &str) -> String {
    // Formula injection: a cell starting with = + - @ (or tab/CR before
    // one) executes as a spreadsheet formula on open. Prefix a quote,
    // the standard neutraliser, before CSV quoting.
    let trimmed = s.trim_start_matches(['\t', '\r']);
    let s_owned;
    let s = if trimmed.starts_with(['=', '+', '-', '@']) {
        s_owned = format!("'{s}");
        &s_owned
    } else {
        s
    };
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// `GET /v1/stats/providers[?range=all|24h|7d|…]` — per-provider aggregates
/// over the same durable-history window as `/v1/usage/analytics` (see
/// [`analytics_entries`]; previously ring-only, so a restart or 500 requests
/// erased the page) plus live circuit state (parity: provider-stats
/// analytics page). `sampled` is the number of entries in the window.
pub async fn stats_providers(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let q = Query::from_uri(&uri);
    let range = match parse_analytics_range(q.get("range")) {
        Ok(range) => range,
        Err(e) => return crate::errors::ApiError::new(400, e).into(),
    };
    let cache_key = format!("stats-providers:{}", range.label);
    let body = cached_dashboard_body(state, cache_key, &STATS_PROVIDERS_COMPUTE_LOCK, move |st| {
        stats_providers_body(st, &range)
    })
    .await;
    cached_json(body)
}

fn stats_providers_body(state: &AppState, range: &AnalyticsRange) -> serde_json::Value {
    // provider -> (requests, errors, latency sum, prompt tokens, completion tokens)
    let mut agg: std::collections::BTreeMap<String, (u64, u64, u64, u64, i64)> =
        std::collections::BTreeMap::new();
    let (durable, ring_only) =
        analytics_fold(state, range, crate::server::security::now_ms(), &mut |e| {
            let a = agg
                .entry(e.provider.unwrap_or("(unrouted)").to_string())
                .or_insert((0, 0, 0, 0, 0));
            a.0 += 1;
            if e.status >= 400 {
                a.1 += 1;
            }
            a.2 += e.latency_ms;
            if e.status < 400 {
                a.3 += e.prompt_tokens;
                a.4 += e.completion_tokens as i64;
            }
        });
    let sampled = durable + ring_only;
    let live: HashMap<String, _> = state
        .provider_runtime_snapshot()
        .into_iter()
        .map(|p| (p.id.clone(), p))
        .collect();
    let mut providers: Vec<serde_json::Value> = Vec::new();
    for (name, (requests, errors, lat_sum, tin, tout)) in agg {
        let rt = live.get(&name);
        providers.push(serde_json::json!({
            "provider": name,
            "requests": requests,
            "errors": errors,
            "success_rate": success_rate_pct(requests, errors),
            "avg_latency_ms": lat_sum.checked_div(requests).unwrap_or(0),
            "prompt_tokens": tin,
            "completion_tokens": tout,
            "cooldown_ms": rt.map(|p| p.cooldown_ms).unwrap_or(0),
            "cooldown_reason": rt.and_then(|p| p.cooldown_reason.clone()),
            "cooldown_scope": rt.and_then(|p| p.cooldown_scope.clone()),
            "cooldown_model": rt.and_then(|p| p.cooldown_model.clone()),
            "cooling_accounts": rt.map(|p| p.cooling_accounts).unwrap_or(0),
            "account_count": rt.map(|p| p.account_count).unwrap_or(0),
            "in_flight": rt.map(|p| p.in_flight).unwrap_or(0),
            "has_key": rt.map(|p| p.has_key).unwrap_or(false),
            "format": rt.map(|p| p.format.clone()).unwrap_or_else(|| "unknown".into()),
        }));
    }
    serde_json::json!({
        "providers": providers, "sampled": sampled, "range": range.label,
    })
}

/// `GET /v1/combo-health` — per-combo success/latency from the request log.
pub async fn combo_health(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    // Home + combos pages poll this; resolving every combo per poll
    // is the expensive part, and 5s of staleness on a health board
    // is invisible (same TTL as the aggregate cache). Single-flight
    // via cached_dashboard_body.
    let body = cached_dashboard_body(
        state.clone(),
        format!(
            "combo-health:{}:{}",
            state.combos.generation(),
            state.provider_connections.generation()
        ),
        &COMBO_HEALTH_COMPUTE_LOCK,
        |st| combo_health_body(st),
    )
    .await;
    cached_json(body)
}

fn combo_health_body(state: &AppState) -> serde_json::Value {
    // Two sources: static `[[combos]]` in the config and dashboard-managed
    // entries (`combos.json`). The managed store is where every dashboard
    // combo lives — reading only the config list made this endpoint answer
    // `combos: []` on a deployment whose combos were all managed.
    struct Row {
        name: String,
        strategy: Option<String>,
        providers: Vec<String>,
        models: Vec<String>,
    }
    // Precedence must be the one dispatch actually uses, or one payload would
    // describe two different combos (`members` from here, `model_status` from
    // `resolve_candidates`). Dispatch rules, read off `router/combo.rs`:
    //   · first *enabled managed* definition wins (`combo_reference`);
    //   · a definition with no `providers` yields no candidates
    //     (`candidates_for_combo` returns `None` on `providers.is_empty()`),
    //     so it cannot stand in for a config combo;
    //   · duplicates resolve to the first such definition, not the last.
    let mut merged: Vec<Row> = Vec::new();
    for c in &state.config.combos {
        if merged.iter().any(|r| r.name == c.name) {
            continue; // first config definition wins
        }
        merged.push(Row {
            name: c.name.clone(),
            strategy: c.strategy.clone(),
            providers: c.providers.clone(),
            models: c.models.clone(),
        });
    }
    let mut from_managed: Vec<String> = Vec::new();
    for managed in state.combos.list() {
        if !managed.enabled {
            continue;
        }
        let row = Row {
            name: managed.name.clone(),
            strategy: managed.strategy.clone(),
            providers: managed.providers.clone(),
            models: managed.models.clone(),
        };
        if from_managed.iter().any(|n| *n == row.name) {
            continue; // a duplicate managed name: dispatch takes the first
        }
        if row.providers.is_empty() {
            // No candidates of its own — surface it only when there is no
            // config definition to describe instead, so `members` never
            // contradicts where `resolve_candidates` actually lands.
            if merged.iter().any(|r| r.name == row.name) {
                continue;
            }
        } else {
            from_managed.push(row.name.clone());
        }
        match merged.iter_mut().find(|r| r.name == row.name) {
            Some(existing) => *existing = row,
            None => merged.push(row),
        }
    }

    // The request log is a 500-entry ring: counting from a snapshot silently
    // drops everything older than the last 500 requests, which made a busy
    // combo's cumulative figure stop growing. Cumulative per-model counters are
    // appended on every write and never rotated, so they carry the real total.
    // Snapshot rows still contribute for entries written before the combo field
    // existed (`combo_known == false`), which the counters never saw.
    let entries = state.request_log_snapshot(1000);
    // Group the cumulative counters by combo once, and prefilter the
    // legacy ring rows once: scanning the whole aggregate map and the
    // whole ring inside the per-combo loop made one health poll
    // combos x (aggregates + ring) before any combo even resolved.
    // Grouping preserves each combo's aggregate iteration order, and
    // the snapshot also drops the aggregates lock before the
    // per-combo resolutions below instead of holding it across them.
    let mut aggregates_by_combo: std::collections::HashMap<
        String,
        Vec<(String, u64, u64, u64)>,
    > = std::collections::HashMap::new();
    {
        let aggregates = state
            .model_aggregates
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for ((combo_name, model), agg) in aggregates.iter() {
            aggregates_by_combo
                .entry(combo_name.clone())
                .or_default()
                .push((model.clone(), agg.requests, agg.errors, agg.latency_total));
        }
    }
    let legacy_entries: Vec<_> = entries.iter().filter(|e| !e.combo_known).collect();
    // Group those legacy rows by credited combo once (see
    // `legacy_entries_by_combo`): filtering the prefiltered rows
    // again inside every combo's loop still cost combos x legacy
    // rows per poll.
    let combo_keys: Vec<(&str, &[String], &[String])> = merged
        .iter()
        .map(|c| (c.name.as_str(), c.providers.as_slice(), c.models.as_slice()))
        .collect();
    let legacy_by_combo = legacy_entries_by_combo(&legacy_entries, &combo_keys);
    // One roster snapshot for every candidate judged below:
    // overlapping combos repeat providers/models, and per-candidate
    // truth re-cloned each provider pool (plus a whole-registry
    // config-credential walk for account-less candidates) every
    // time. Live gates still judge fresh per candidate.
    let truth_snapshot = crate::router::combo::CandidateTruthSnapshot::new();
    let out: Vec<serde_json::Value> = merged
        .iter()
        .enumerate()
        .map(|(combo_idx, c)| {
            // Per routed model: which concrete `provider/model` actually served
            // this combo, and how often. Derived from `routed_model` (set since
            // the combo/model split), so a combo of three models shows its
            // real load distribution rather than an aggregate.
            let mut by_model: Vec<(String, u64, u64, u64)> =
                aggregates_by_combo.remove(&c.name).unwrap_or_default();

            // Legacy rows: written before entries carried `combo`, so the
            // counters never saw them. Matched by model/provider instead,
            // grouped once above in ring order.
            for e in &legacy_by_combo[combo_idx] {
                let Some(rm) = e.routed_model.as_deref() else {
                    continue;
                };
                match by_model.iter_mut().find(|(m, _, _, _)| m == rm) {
                    Some((_, n, err, t)) => {
                        *n += 1;
                        if e.status >= 400 {
                            *err += 1;
                        }
                        *t += e.latency_ms;
                    }
                    None => {
                        by_model.push((rm.to_string(), 1, u64::from(e.status >= 400), e.latency_ms))
                    }
                }
            }

            by_model.sort_by(|a, b| b.1.cmp(&a.1));
            let requests: u64 = by_model.iter().map(|(_, n, _, _)| *n).sum();
            let errors: u64 = by_model.iter().map(|(_, _, e, _)| *e).sum();
            let lat: u64 = by_model.iter().map(|(_, _, _, t)| *t).sum();

            let by_model: Vec<serde_json::Value> = by_model
                .into_iter()
                .map(|(model, n, err, t)| {
                    serde_json::json!({
                        "model": model,
                        "requests": n,
                        "errors": err,
                        "avg_latency_ms": t.checked_div(n).unwrap_or(0),
                    })
                })
                .collect();

            // Live state of every candidate this combo can land on. A combo is
            // "healthy" only while its members are reachable, so the answer to
            // "is this combo fine" needs the ban/cooldown state next to the
            // historical counters.
            // Resolve exactly once: `resolve_candidates` has side effects
            // (round-robin cursor, random picks) and its result feeds two
            // fields below. Calling it twice made `resolved` and
            // `model_status` disagree inside one payload and advanced the
            // cursor twice per poll. The guard keeps the read pure.
            let _preview = crate::router::combo::PreviewGuard::enter();
            let resolved_candidates = crate::router::combo::resolve_candidates(&state, &c.name);
            let model_status: Vec<serde_json::Value> = resolved_candidates
                .iter()
                .map(|cand| {
                    if !state.registry.contains(&cand.provider) {
                        return serde_json::json!({
                            "model": format!("{}/{}", cand.provider, cand.model),
                            "state": "unknown_provider",
                            "reachable": false,
                            "remaining_ms": 0,
                            "provider_available": false,
                            "pinnedConnectionId": cand.pinned_connection_id,
                            "allowedConnectionIds": cand.allowed_connection_ids,
                            "cooldownReason": "unknown-provider",
                            "cooldownScope": "provider",
                            "accounts": [],
                        });
                    }
                    // THE lane truth, same verdict dispatch/skip/
                    // ordering judge: account rows aggregate each
                    // identity's lanes to its best lane verdict.
                    let truth =
                        crate::router::combo::candidate_truth_in(state, cand, &truth_snapshot);
                    let banned = truth
                        .lanes
                        .iter()
                        .any(|lane| lane.components.iter().any(|c| c.reason == "model-banned"));
                    let reachable = truth.serviceable();
                    let mut account_rows: Vec<serde_json::Value> = Vec::new();
                    let mut identities: Vec<Option<String>> = Vec::new();
                    for lane in &truth.lanes {
                        if !identities.contains(&lane.lane.connection_id) {
                            identities.push(lane.lane.connection_id.clone());
                        }
                    }
                    for identity in &identities {
                        let verdict = truth
                            .lanes
                            .iter()
                            .filter(|lane| &lane.lane.connection_id == identity)
                            .min_by_key(|lane| (!lane.serviceable(), lane.freeing_key()))
                            .expect("identity has a lane")
                            .lane_wait();
                        let lane_reachable = verdict.reason.is_none();
                        account_rows.push(serde_json::json!({
                            "connectionId": identity,
                            "state": if lane_reachable { "available" } else { "cooldown" },
                            "reachable": lane_reachable,
                            "remaining_ms": verdict.wait_ms,
                            "cooldownReason": verdict.reason,
                            "cooldownScope": verdict.scope,
                        }));
                    }
                    let earliest = truth.earliest_lane().map(|lane| lane.lane_wait());
                    let (state_name, wait, reason, scope) = if reachable {
                        ("available", 0, None, None)
                    } else if cand.quota_only {
                        (
                            "unavailable",
                            0,
                            Some("quota-only-held".to_string()),
                            Some("candidate".to_string()),
                        )
                    } else if truth.lanes.is_empty() {
                        (
                            "unavailable",
                            0,
                            truth.no_lane_reason.clone(),
                            Some("account".to_string()),
                        )
                    } else if banned {
                        let verdict = earliest.expect("banned candidate has a lane verdict");
                        (
                            "banned",
                            verdict.wait_ms,
                            verdict.reason.map(str::to_string),
                            verdict.scope.map(str::to_string),
                        )
                    } else {
                        let verdict = earliest.expect("blocked candidate has a lane verdict");
                        (
                            "cooldown",
                            verdict.wait_ms,
                            verdict.reason.map(str::to_string),
                            verdict.scope.map(str::to_string),
                        )
                    };
                    serde_json::json!({
                        "model": format!("{}/{}", cand.provider, cand.model),
                        "state": state_name,
                        "reachable": reachable,
                        "remaining_ms": if reachable { 0 } else { wait.max(0) },
                        "provider_available": reachable,
                        "pinnedConnectionId": cand.pinned_connection_id,
                        "allowedConnectionIds": cand.allowed_connection_ids,
                        "cooldownReason": reason,
                        "cooldownScope": scope,
                        "accounts": account_rows,
                    })
                })
                .collect();
            serde_json::json!({
                "combo": c.name,
                "strategy": c.strategy.clone().unwrap_or_else(|| "priority".into()),
                "members": c.providers,
                "models": c.models,
                // Steps may reference other combos / `auto/*`; show what they
                // expand to so a nested chain is inspectable at a glance.
                "resolved": resolved_candidates
                    .iter()
                    .take(12)
                    .map(|candidate| format!("{}/{}", candidate.provider, candidate.model))
                    .collect::<Vec<String>>(),
                "requests": requests,
                "errors": errors,
                "success_rate": success_rate_pct(requests, errors),
                "avg_latency_ms": if requests == 0 { 0 } else { lat / requests },
                "by_model": by_model,
                "model_status": model_status,
                "members_available": model_status.iter().filter(|m| m["reachable"] == true).count(),
            })
        })
        .collect();
    serde_json::json!({ "combos": out, "sampled": entries.len() })
}

/// Filter + page the audit ring: `(page, total_matched)`. `action` accepts
/// a comma list, `ok=true|false` splits successes from failures, and `q`
/// substring-matches action and detail.
fn audit_matches(
    e: &crate::state::AuditEntry,
    actions: &[&str],
    ok: Option<bool>,
    text: Option<&str>,
) -> bool {
    (actions.is_empty() || actions.contains(&e.action.as_str()))
        && ok.is_none_or(|want| e.ok == want)
        && text.is_none_or(|t| {
            e.action.to_lowercase().contains(t) || e.detail.to_lowercase().contains(t)
        })
}

/// Exclude-own-dimension audit facets over ring rows (SQL mode counts
/// in the store): action counts ignore the action filter, ok counts
/// ignore the ok filter, text applies to both.
fn audit_facets_ring(
    entries: &[crate::state::AuditEntry],
    q: &Query,
) -> crate::history::AuditFacets {
    let actions = q.list("action");
    let ok = q.get("ok").map(|v| v == "true" || v == "1");
    let text = q
        .get("q")
        .filter(|t| !t.trim().is_empty())
        .map(|t| t.trim().to_lowercase());
    let mut action: std::collections::HashMap<String, u64> = Default::default();
    let mut ok_counts: std::collections::HashMap<String, u64> = Default::default();
    for e in entries {
        if audit_matches(e, &[], ok, text.as_deref()) {
            *action.entry(e.action.clone()).or_default() += 1;
        }
        if audit_matches(e, &actions, None, text.as_deref()) {
            *ok_counts.entry(e.ok.to_string()).or_default() += 1;
        }
    }
    crate::history::AuditFacets {
        action: action.into_iter().collect(),
        ok: ok_counts.into_iter().collect(),
    }
}

fn audit_facet_json(facets: crate::history::AuditFacets) -> serde_json::Value {
    let dim = |values: Vec<(String, u64)>| {
        let distinct = values.len();
        let mut rows = values;
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        serde_json::json!({
            "values": rows.into_iter().take(LOG_FACET_LIMIT)
                .map(|(value, count)| serde_json::json!({ "value": value, "count": count }))
                .collect::<Vec<_>>(),
            "distinct": distinct,
        })
    };
    serde_json::json!({ "action": dim(facets.action), "ok": dim(facets.ok) })
}

fn audit_page(
    entries: &[crate::state::AuditEntry],
    q: &Query,
    offset: usize,
    limit: usize,
) -> (Vec<crate::state::AuditEntry>, usize) {
    let actions = q.list("action");
    let ok = q.get("ok").map(|v| v == "true" || v == "1");
    let text = q
        .get("q")
        .filter(|t| !t.trim().is_empty())
        .map(|t| t.trim().to_lowercase());
    let matched: Vec<&crate::state::AuditEntry> = entries
        .iter()
        .filter(|e| audit_matches(e, &actions, ok, text.as_deref()))
        .collect();
    let total = matched.len();
    (
        matched
            .into_iter()
            .skip(offset)
            .take(limit)
            .cloned()
            .collect(),
        total,
    )
}

/// `GET /v1/audit` — management-action audit log (parity: audit-log page).
/// Same pagination contract as `/v1/logs` (`limit`/`offset`/`total`/
/// `has_more`/`next_offset`). In SQLite mode the page is a SQL query over
/// the whole retained audit table (`source: "sqlite"`), so matches older
/// than the 500-entry ring are found; in JSONL fallback the whole ring is
/// scanned before filtering (`source: "ring"`). `ring_entries`/
/// `ring_capacity` name the in-memory window either way. `facets`
/// counts action/ok exclude-own-dimension, like `/v1/logs`.
pub async fn audit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let q = Query::from_uri(&uri);
    if let Some(e) = q.invalid_filter() {
        return e.into();
    }
    let limit: usize = q.parse("limit").unwrap_or(200).clamp(1, 1000);
    let offset: usize = q.parse("offset").unwrap_or(0);
    let ring_entries = state.audit_snapshot(crate::state::AUDIT_LOG_CAPACITY).len();
    let actions = q.list("action");
    let ok = q.get("ok").map(|v| v == "true" || v == "1");
    let (page, total, source, facets) =
        match state.audit_page(&actions, ok, q.get("q"), offset, limit) {
            Some((page, total)) => {
                let facets = state
                    .audit_facets(&actions, ok, q.get("q"))
                    .unwrap_or_default();
                (page, total, "sqlite", facets)
            }
            None => {
                let entries = state.audit_snapshot(crate::state::AUDIT_LOG_CAPACITY);
                let (page, total) = audit_page(&entries, &q, offset, limit);
                let facets = audit_facets_ring(&entries, &q);
                (page, total, "ring", facets)
            }
        };
    let returned = page.len();
    let has_more = offset.saturating_add(returned) < total;
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({
            "audit": page,
            "total": total,
            "returned": returned,
            "offset": offset,
            "limit": limit,
            "has_more": has_more,
            "next_offset": if has_more { Some(offset + returned) } else { None },
            "facets": audit_facet_json(facets),
            "ring_entries": ring_entries,
            "ring_capacity": crate::state::AUDIT_LOG_CAPACITY,
            "source": source,
        })),
    )
        .into_response()
}

/// `GET /v1/audit/export?format=csv|json[&action=&ok=&q=]` — every
/// audit row matching the filters, newest first. Unlike `/v1/audit`
/// this is not page-capped: export means all of them (the retained
/// table in SQLite mode, the whole ring otherwise), so a compliance
/// pull never silently truncates at a page size.
pub async fn audit_export(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let q = Query::from_uri(&uri);
    if let Some(e) = q.invalid_filter() {
        return e.into();
    }
    let actions = q.list("action");
    let ok = q.get("ok").map(|v| v == "true" || v == "1");
    let rows = match state.audit_export(&actions, ok, q.get("q")) {
        Some(rows) => rows,
        None => {
            let entries = state.audit_snapshot(crate::state::AUDIT_LOG_CAPACITY);
            let (rows, _) = audit_page(&entries, &q, 0, usize::MAX);
            rows
        }
    };
    if q.get("format") == Some("csv") {
        let mut out = String::from("ts_ms,action,detail,ok,actor,ip,request_id\n");
        for r in &rows {
            out.push_str(&format!(
                "{},{},{},{},{},{},{}\n",
                r.ts_ms,
                csv_cell(&r.action),
                csv_cell(&r.detail),
                r.ok,
                csv_cell(&r.actor),
                csv_cell(&r.ip),
                csv_cell(&r.request_id)
            ));
        }
        return (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"omniroute-audit.csv\"",
                ),
            ],
            out,
        )
            .into_response();
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".into()),
    )
        .into_response()
}

/// Read VmRSS from /proc/self/status (Linux); 0 elsewhere.
pub fn read_self_rss_kb() -> i64 {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("VmRSS:"))
                    .and_then(|l| l.split_whitespace().nth(1).map(str::to_string))
            })
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    }
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

/// `GET /v1/provider-catalog` — upstream provider catalog joined with live
/// connection state (drives the Providers page chips/sections/cards).
///
/// Parity: the original's Providers page builds per-card stats via
/// `getProviderStats` (connected/error/warning/total + errorCode/errorTime +
/// allDisabled + expiry + codex tier) over `/api/providers` connections, plus
/// compatible provider nodes, expirations, blocked no-auth ids and OpenRouter
/// popularity stats. Subscription OAuth execution is supported for Codex and
/// Antigravity; aggregate expiry warnings and the OpenRouter feed are not yet
/// implemented, so those aggregate fields are returned honestly
/// (warning 0, expiry null, stats []) — never faked — while the shape matches
/// the original so the page renders identically.
pub async fn provider_catalog(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    // 255KB body built by cloning every catalog entry and joining
    // live connection state; providers/home poll it. Same 5s
    // single-flight cache as the other dashboard aggregates --
    // The cache key carries connection/prefix generations, so an
    // edit is visible on the next fetch, not after the TTL; only
    // live circuit state can lag up to the TTL.
    let body = cached_dashboard_body(
        state.clone(),
        format!(
            "provider-catalog:{}:{}",
            state.provider_connections.generation(),
            state.provider_prefixes.generation()
        ),
        &PROVIDER_CATALOG_COMPUTE_LOCK,
        |st| provider_catalog_body(st),
    )
    .await;
    cached_json(body)
}

/// Connection snapshot grouped by provider, each group in store
/// order with its store position: a catalog row matches its id
/// plus canonical id, and merging the two groups by position
/// reproduces the old per-row filter's order exactly (first
/// match, connection ids, counts) without rescanning every
/// connection per row.
type ConnectionsByProvider<'a> = HashMap<
    &'a str,
    Vec<(usize, &'a crate::server::providers_admin::ProviderConnection)>,
>;

fn connections_by_provider(
    connections: &[crate::server::providers_admin::ProviderConnection],
) -> ConnectionsByProvider<'_> {
    let mut by_provider: ConnectionsByProvider<'_> = HashMap::new();
    for (position, connection) in connections.iter().enumerate() {
        by_provider
            .entry(connection.provider.as_str())
            .or_default()
            .push((position, connection));
    }
    by_provider
}

fn matching_connections<'a>(
    by_provider: &ConnectionsByProvider<'a>,
    id: &str,
    canonical_id: &str,
) -> Vec<&'a crate::server::providers_admin::ProviderConnection> {
    let mine = by_provider.get(id).map(Vec::as_slice).unwrap_or(&[]);
    if canonical_id == id {
        return mine.iter().map(|(_, c)| *c).collect();
    }
    let canonical = by_provider
        .get(canonical_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut merged = Vec::with_capacity(mine.len() + canonical.len());
    let (mut a, mut b) = (0, 0);
    while a < mine.len() && b < canonical.len() {
        if mine[a].0 < canonical[b].0 {
            merged.push(mine[a].1);
            a += 1;
        } else {
            merged.push(canonical[b].1);
            b += 1;
        }
    }
    merged.extend(mine[a..].iter().map(|(_, c)| *c));
    merged.extend(canonical[b..].iter().map(|(_, c)| *c));
    merged
}

/// Runtime snapshot indexed by every catalog id it can answer
/// for: a row's live entry was the first runtime whose id equals
/// the row id or ends with `-{id}` (linear find, allocating that
/// suffix per comparison). A runtime id answers for itself and
/// for every suffix after a `-`, so indexing those candidates
/// first-wins keeps the earliest runtime in snapshot order --
/// an earlier `x-openai` still beats a later exact `openai`.
fn runtime_by_catalog_id(
    runtime: &[crate::state::ProviderRuntime],
) -> HashMap<&str, &crate::state::ProviderRuntime> {
    let mut by_id: HashMap<&str, &crate::state::ProviderRuntime> = HashMap::new();
    for entry in runtime {
        by_id.entry(entry.id.as_str()).or_insert(entry);
        for (at, ch) in entry.id.char_indices() {
            if ch == '-' {
                by_id.entry(&entry.id[at + 1..]).or_insert(entry);
            }
        }
    }
    by_id
}

fn provider_catalog_body(state: &AppState) -> serde_json::Value {
    let catalog = provider_catalog_value();
    let connections = state.provider_connections.all_unmasked();
    let runtime = state.provider_runtime_snapshot();
    let known_ids = crate::server::provider_prefixes::known_provider_ids(state);
    // One index/snapshot set for the whole catalog; per row this
    // used to rescan every connection (matching, models,
    // capability metadata), linear-find the runtime snapshot
    // allocating a `-{id}` suffix per comparison, rescan the
    // known-provider set deriving prefixes, and rescan the
    // override/free-catalog lists per model/row.
    let combo_usage = combo_usage_index(state);
    let by_provider = connections_by_provider(&connections);
    let runtime_by_id = runtime_by_catalog_id(&runtime);
    let prefixes = state.provider_prefixes.prefix_index(&known_ids);
    let tag_index = crate::server::capability_tags::CapabilityTagsIndex::new(state, &connections);
    let listed: Vec<serde_json::Value> = catalog
        .as_array()
        .map(|a| {
            a.iter()
                .map(|p| {
                    let id = p.get("id").and_then(|v| v.as_str()).unwrap_or_default();
                    let canonical_id = crate::registry::resolve_provider_alias(id).unwrap_or(id);
                    let matching = matching_connections(&by_provider, id, canonical_id);
                    let conn = matching.first();
                    let live = runtime_by_id.get(id).copied();
                    let has_key = live.map(|l| l.has_key).unwrap_or(false)
                        || matching.iter().any(|c| {
                            c.api_key.is_some()
                                || c.oauth.access_token.is_some()
                                || c.oauth.refresh_token.is_some()
                        });
                    let total = matching.len();
                    let connected = matching.iter().filter(|c| c.enabled).count();
                    let all_disabled = total > 0 && connected == 0;
                    let cooldown_ms = live.map(|l| l.cooldown_ms).unwrap_or(0);
                    // models drivers the "search by model" filter (parity:
                    // static registry + live connection manual/synced lists,
                    // minus per-connection hidden models). When any connection
                    // has synced its authoritative model list (synced_at_ms > 0),
                    // the built-in registry seeds are dropped — they would only
                    // repeat a synced id — while hand-added models stay.
                    // Visible set is backend truth: enabled accounts,
                    // provider-wide hidden union, no resurrection when
                    // everything is hidden or all accounts disabled.
                    let mut models = if total > 0 && connected == 0 {
                        Vec::new()
                    } else if total > 0 {
                        // Exact-id group only, as models_for_provider
                        // judged it; canonical matches above do not
                        // contribute models.
                        let candidates: Vec<_> = by_provider
                            .get(id)
                            .map(|group| group.iter().map(|(_, c)| *c).collect())
                            .unwrap_or_default();
                        state.models_for_provider_from(id, &candidates)
                    } else {
                        state.registry.models_for(id)
                    };
                    // No connection under this row's spelling does not
                    // mean unconnected: an alias-spelled connection
                    // (`tavily-search`) hides the search surface for
                    // the plain row too, so its registry seed must
                    // not re-advertise `search` (see `model_is_hidden`).
                    if crate::search::SearchKind::for_provider(id).is_some()
                        && state.model_is_hidden(id, "search")
                    {
                        models.retain(|m| !m.eq_ignore_ascii_case("search"));
                    }
                    let mut v = p.clone();
                    if crate::oauth::is_subscription_provider(canonical_id) {
                        v["category"] = serde_json::json!("oauth");
                        v["auth"] = serde_json::json!("oauth");
                    }
                    v["prefix"] = serde_json::json!(prefixes.prefix_for(id));
                    v["defaultPrefix"] = serde_json::json!(prefixes.default_prefix(id));
                    v["customPrefix"] = serde_json::json!(prefixes.is_custom(id));
                    // Capability tags replace serviceKinds: derived from
                    // the catalogue row, known models, and the free
                    // catalog (see capability_tags.rs).
                    if let Some(obj) = v.as_object_mut() {
                        obj.remove("serviceKinds");
                    }
                    v["capabilityTags"] = serde_json::json!(tag_index.tags_visible(
                        id,
                        Some(p),
                        &models,
                        None,
                        total > 0,
                    ));
                    v["canonicalId"] = serde_json::json!(canonical_id);
                    {
                        let reg = state.registry.get(id);
                        let raw_base = reg
                            .as_ref()
                            .map(|e| e.base_url.clone())
                            .filter(|b| !b.is_empty());
                        let placeholder = reg.as_ref().is_some_and(|e| e.requires_base_url)
                            || raw_base
                                .as_deref()
                                .is_some_and(|b| !crate::config::is_usable_base_url(b));
                        v["baseUrl"] = serde_json::json!(if placeholder { None } else { raw_base });
                        v["exampleBaseUrl"] = serde_json::json!(
                            placeholder
                                .then(|| { crate::registry::example_base_url(canonical_id) })
                        );
                        v["requiresBaseUrl"] =
                            serde_json::json!(reg.as_ref().is_some_and(|e| e.requires_base_url));
                        v["isLocal"] = serde_json::json!(reg.as_ref().is_some_and(|e| e.is_local));
                        v["keyRequired"] = match reg.as_ref() {
                            None => serde_json::Value::Null,
                            Some(e) => {
                                serde_json::json!(e.auth_type != crate::registry::AuthType::Local)
                            }
                        };
                        // Honest seed classification: zero-model
                        // providers are probe-able hints, catalog-only
                        // rows are directory entries, neither fakes a
                        // model list. Eli's catalog UI renders seedLabel.
                        v["seedClassification"] = serde_json::json!(match reg.as_ref() {
                            Some(e) => e.seed_classification(),
                            None => "unregistered",
                        });
                        v["seedLabel"] = serde_json::json!(match reg.as_ref() {
                            Some(e) => e.seed_label(),
                            None => "Catalog directory entry — not a routable provider",
                        });
                    }
                    v["connected"] = serde_json::json!(connected > 0);
                    v["hasKey"] = serde_json::json!(has_key);
                    v["cooldownMs"] = serde_json::json!(cooldown_ms);
                    v["cooldownReason"] =
                        serde_json::json!(live.and_then(|l| l.cooldown_reason.clone()));
                    v["coolingAccounts"] =
                        serde_json::json!(live.map(|l| l.cooling_accounts).unwrap_or(0));
                    v["accountCount"] =
                        serde_json::json!(live.map(|l| l.account_count).unwrap_or(0));
                    v["comboUsage"] = combo_usage(state, id, None);
                    v["inFlight"] = serde_json::json!(live.map(|l| l.in_flight).unwrap_or(0));
                    v["connectionId"] = serde_json::json!(conn.map(|c| c.id.clone()));
                    v["connectionIds"] = serde_json::json!(
                        matching.iter().map(|c| c.id.clone()).collect::<Vec<_>>()
                    );
                    v["enabled"] = serde_json::json!(conn.map(|c| c.enabled).unwrap_or(false));
                    v["models"] = serde_json::json!(models);
                    // Original `getProviderStats` shape for ProviderCard.
                    v["stats"] = serde_json::json!({
                        "total": total,
                        "connected": connected,
                        "error": if cooldown_ms > 0 && connected == 0 { total } else { 0 },
                        "warning": 0,
                        "warningMaxFailures": 0,
                        "warningLastFailureRelative": null,
                        "errorCode": null,
                        "errorTime": null,
                        "allDisabled": all_disabled,
                        "expiryStatus": null,
                        "codexServiceTier": null,
                    });
                    v
                })
                .collect()
        })
        .unwrap_or_default();
    // Custom provider nodes: short-slug ids with a declared kind, plus
    // legacy compatible-family ids. One node per connection.
    let compatible_nodes: Vec<serde_json::Value> = connections
        .iter()
        .filter(|c| c.effective_custom_kind().is_some())
        .map(|c| {
            let custom_kind = c.effective_custom_kind();
            let kind = match custom_kind {
                Some(crate::registry::CustomProviderKind::ClaudeCode) => "claudeCode",
                Some(crate::registry::CustomProviderKind::Anthropic) => "anthropic",
                Some(crate::registry::CustomProviderKind::Gemini) => "gemini",
                Some(crate::registry::CustomProviderKind::Responses) => "responses",
                _ => "openai",
            };
            let mut node_models = if c.enabled {
                let mut v = c.model_list.clone();
                v.extend(c.synced_models.clone());
                v.retain(|m| !c.hidden_models.contains(m));
                if crate::search::SearchKind::for_provider(&c.provider).is_some()
                    && state.model_is_hidden(&c.provider, "search")
                {
                    v.retain(|m| !m.eq_ignore_ascii_case("search"));
                }
                v.sort();
                v.dedup();
                v
            } else {
                Vec::new()
            };
            serde_json::json!({
                "id": c.provider,
                "connectionId": c.id,
                "name": if c.name.is_empty() { c.provider.clone() } else { c.name.clone() },
                "kind": kind,
                "customKind": custom_kind.map(|k| k.as_str()),
                "apiType": c.api_type,
                "prefix": prefixes.prefix_for(&c.provider),
                "defaultPrefix": prefixes.default_prefix(&c.provider),
                "customPrefix": prefixes.is_custom(&c.provider),
                "capabilityTags": tag_index.tags_visible(
                    &c.provider, None, &node_models, c.api_type.as_deref(), true),
                "enabled": c.enabled,
                "hasKey": c.api_key.is_some() || c.oauth.access_token.is_some() || c.oauth.refresh_token.is_some(),
                "seedClassification": "operator-supplied",
                "seedLabel": "Operator-supplied endpoint — models come from the connection",
                "models": node_models.clone(),
                "stats": {
                    "total": 1,
                    "connected": if c.enabled { 1 } else { 0 },
                    "error": 0, "warning": 0,
                    "allDisabled": !c.enabled,
                    "expiryStatus": null,
                },
            })
        })
        .collect();
    serde_json::json!({
        "providers": listed, "total": listed.len(),
        "compatibleNodes": compatible_nodes,
        // Honest stubs: the Rust build tracks no expirations, no blocked
        // no-auth list and no OpenRouter popularity feed.
        "expirations": {"summary": {"expired": 0, "expiringSoon": 0}, "list": []},
        "blockedProviders": [],
        "openRouterStats": [],
    })
}

/// Category lookup for the batch-test mode filter (built from the catalog).
fn provider_category_of(catalog: &serde_json::Value, id: &str) -> Option<String> {
    catalog.as_array()?.iter().find_map(|p| {
        if p.get("id").and_then(|v| v.as_str()) == Some(id) {
            p.get("category")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        } else {
            None
        }
    })
}

fn is_compatible_provider_id(id: &str) -> bool {
    id.starts_with("openai-compatible") || id.starts_with("anthropic-compatible")
}

/// `POST /v1/providers/test-batch` — test many connections by group.
///
/// Parity: the original's `/api/providers/test-batch` (`mode` = all |
/// provider | oauth | free | no-auth | apikey | compatible | web-cookie |
/// search | audio | local | upstream-proxy | cloud-agent | ide | selected).
/// Probes run sequentially with the shared 1-token ping; the response shape
/// (`mode` / `results[]` / `summary{total,passed,failed}` / `testedAt`)
/// matches the original so the dashboard's TestResults modal renders as-is.
pub async fn providers_test_batch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let body: serde_json::Value = match crate::parse_json_object_body(&bytes) {
        Ok(body) => body,
        Err(e) => return crate::errors::ApiError::new(400, e).into(),
    };
    let mode = body.get("mode").and_then(|m| m.as_str()).unwrap_or("all");
    let provider_id = body
        .get("providerId")
        .and_then(|p| p.as_str())
        .unwrap_or_default();
    let wanted_ids: std::collections::HashSet<String> = body
        .get("connectionIds")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let catalog = provider_catalog_value();
    let all = state.provider_connections.all_unmasked();
    // mode=selected reaches explicit ids (even disabled); every other mode
    // tests enabled connections only (original semantics).
    let mut targets: Vec<_> = if mode == "selected" {
        all.iter()
            .filter(|c| wanted_ids.contains(&c.id))
            .cloned()
            .collect()
    } else {
        all.iter().filter(|c| c.enabled).cloned().collect()
    };
    let norm = mode.replace('_', "-");
    if mode == "provider" && !provider_id.is_empty() {
        targets.retain(|c| c.provider == provider_id);
    } else if norm == "compatible" {
        targets.retain(|c| is_compatible_provider_id(&c.provider));
    } else if norm == "free" {
        targets.retain(|c| {
            catalog
                .as_array()
                .map(|a| {
                    a.iter().any(|p| {
                        p.get("id").and_then(|v| v.as_str()) == Some(c.provider.as_str())
                            && p.get("freeTier").and_then(|v| v.as_bool()).unwrap_or(false)
                    })
                })
                .unwrap_or(false)
        });
    } else if norm == "ide" {
        targets.retain(|c| {
            catalog
                .as_array()
                .map(|a| {
                    a.iter().any(|p| {
                        p.get("id").and_then(|v| v.as_str()) == Some(c.provider.as_str())
                            && p.get("ide").and_then(|v| v.as_bool()).unwrap_or(false)
                    })
                })
                .unwrap_or(false)
        });
    } else if !["all", "provider", "selected"].contains(&norm.as_str()) {
        let want = norm.clone();
        targets.retain(|c| {
            if is_compatible_provider_id(&c.provider) {
                return false;
            }
            match provider_category_of(&catalog, &c.provider).as_deref() {
                Some("noauth") => want == "no-auth" || want == "noauth",
                Some("web-cookie") => want == "web-cookie" || want == "webcookie",
                Some("upstream-proxy") => want == "upstream-proxy" || want == "upstreamproxy",
                Some("cloud-agent") => want == "cloud-agent" || want == "cloudagent",
                Some(cat) => cat == want,
                None => false,
            }
        });
    }
    if targets.is_empty() {
        return (
            StatusCode::OK,
            axum::Json(serde_json::json!({
                "mode": mode, "providerId": if provider_id.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(provider_id.to_string()) },
                "results": [], "testedAt": chrono_now(),
                "summary": {"total": 0, "passed": 0, "failed": 0},
            })),
        )
            .into_response();
    }
    let mut results = Vec::new();
    for stale in targets.iter().take(200) {
        // Re-read per item: designation during a prior sibling's
        // probe must not leave this gate reading a stale clone.
        let Some(conn) = state.provider_connections.get(&stale.id) else {
            continue;
        };
        let conn = &conn;
        // Admin-tier gate first (its skip shape is established), then
        // the literal-internal opt-in gate every caller owes: a
        // batch run must not dial an internal base the row never
        // opted into, operator included. Skipped per item, never a
        // whole-batch refusal, and no verdict is recorded.
        let skip_error = if crate::server::admin::internal_connection_probe_gate(
            &state, &headers, conn,
        )
        .is_err()
        {
            Some("internal provider connection not probed for an admin API key".to_string())
        } else if let Err(e) =
            crate::server::admin::literal_internal_base_dial_gate(&state, conn)
        {
            Some(e.message)
        } else {
            None
        };
        if let Some(error) = skip_error {
            results.push(serde_json::json!({
                "provider": conn.provider,
                "connectionId": conn.id,
                "connectionName": if conn.name.is_empty() { conn.provider.clone() } else { conn.name.clone() },
                "valid": false,
                "skipped": true,
                "verdict": "inconclusive",
                "failureClass": {"type": "not_proven"},
                "latencyMs": 0,
                "error": error,
                "diagnosis": {"type": "not_proven"},
                "statusCode": null,
            }));
            continue;
        }
        let (ok, latency, detail, verdict) =
            crate::server::admin::probe_connection(&state, conn).await;
        if let Some(entry) = state.registry.get(&conn.provider) {
            crate::server::admin::record_test_verdict(
                &state,
                conn,
                ok,
                &detail,
                verdict,
                entry.auth_type,
            );
        }
        let dtype = if ok {
            serde_json::Value::Null
        } else if detail.to_lowercase().contains("key not proven") {
            serde_json::json!({"type": "not_proven"})
        } else if detail.to_lowercase().contains("security policy") {
            serde_json::json!({"type": "egress_blocked"})
        } else if detail.contains("401")
            || detail.contains("403")
            || detail.to_lowercase().contains("auth")
        {
            serde_json::json!({"type": "upstream_auth_error"})
        } else if detail.contains("429") || detail.to_lowercase().contains("rate") {
            serde_json::json!({"type": "upstream_rate_limited"})
        } else if detail.contains("500") || detail.contains("502") || detail.contains("503") {
            serde_json::json!({"type": "upstream_unavailable"})
        } else {
            serde_json::json!({"type": "network_error"})
        };
        results.push(serde_json::json!({
            "provider": conn.provider,
            "connectionId": conn.id,
            "connectionName": if conn.name.is_empty() { conn.provider.clone() } else { conn.name.clone() },
            "valid": ok,
            "verdict": verdict,
            "failureClass": if verdict == "valid_quota" { serde_json::json!("rate_limited") } else if verdict == "inconclusive" { serde_json::json!("not_proven") } else if ok { serde_json::Value::Null } else { serde_json::json!(crate::server::admin::classify_test_failure(crate::server::admin::status_from_detail(&detail), &detail)) },
            "latencyMs": latency,
            "error": if ok { serde_json::Value::Null } else { serde_json::Value::String(detail.clone()) },
            "diagnosis": dtype,
            "statusCode": null,
        }));
    }
    let passed = results
        .iter()
        .filter(|r| r["valid"].as_bool().unwrap_or(false))
        .count();
    let total = results.len();
    state.audit(
        "provider_connection.test_batch",
        format!("mode={mode} total={total} passed={passed}"),
        true,
    );
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({
            "mode": mode,
            "providerId": if provider_id.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(provider_id.to_string()) },
            "results": results,
            "testedAt": chrono_now(),
            "summary": {"total": total, "passed": passed, "failed": total - passed},
        })),
    )
        .into_response()
}

fn chrono_now() -> String {
    // ISO-8601 without pulling in chrono: seconds since epoch is enough for
    // the dashboard's "testedAt" display; keep the shape stable.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

/// Models shown on the Free Tiers page: only models that are actually free.
///
/// A synced provider list contains the whole paid catalogue too, so it
/// cannot be shown verbatim. A model counts when the free catalog lists it
/// active for this provider (regular ids included — e.g. Cloudflare/Gemini
/// models are free inside the tier quota), or when pricing/name says
/// zero-cost (`:free`, `-free`, catalogued $0).
fn free_tier_models(
    merged_free: &std::collections::HashSet<(String, String)>,
    provider: &str,
    candidates: Vec<String>,
    catalog_free: &std::collections::HashSet<String>,
) -> Vec<String> {
    let mut models: Vec<String> = catalog_free.iter().cloned().collect();
    for model in candidates {
        let lower = model.to_ascii_lowercase();
        if catalog_free.contains(&model)
            || lower.ends_with(":free")
            || lower.ends_with("/free")
            || crate::router::combo::is_free_model_with(merged_free, provider, &model)
        {
            models.push(model);
        }
    }
    models.sort();
    models.dedup();
    models
}

/// `GET /v1/free-tiers` — free-tier catalog for the Free-tiers page.
///
/// Parity: the original's `/dashboard/free-tiers` budget card
/// (`/api/free-tier/summary`). The original sums pool budgets into a headline
/// token figure (~1.47B/mo); that accounting lives in its radar/free-tier
/// service and is deliberately NOT reproduced here — the Rust build reports
/// the catalog (151 free-tier entries with per-provider notes) plus live
/// connection state, and never a summed figure it cannot verify.
pub async fn free_tiers(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    (StatusCode::OK, axum::Json(free_tiers_body(&state))).into_response()
}

fn free_tiers_body(state: &AppState) -> serde_json::Value {
    let catalog = provider_catalog_value();
    let free_catalog = crate::free_catalog::merged_from_data_dir(&state.config.data_dir);
    let merged_free = crate::free_catalog::merged_free_set(&state.config.data_dir);
    let connections = state.provider_connections.all_unmasked();
    // One snapshot/index set for the whole listing: per free-tier
    // row this used to rescan every connection for the matching
    // set, rescan them again inside models_for_provider, rescan
    // connections/overrides/free baseline per model inside
    // capability_tags_visible, and rescan every free-catalog entry
    // for its active models -- the same per-row store scans the
    // provider catalog already indexed away. Grouping/indexing
    // once keeps matching order, model verdicts and tags identical.
    let by_provider = connections_by_provider(&connections);
    let tag_index = crate::server::capability_tags::CapabilityTagsIndex::new(state, &connections);
    // Active free-catalog models by every id an entry answers for:
    // its own id and that id without a `-free` suffix (a row also
    // matches by its slug, looked up beside its id below).
    let mut catalog_free_by_id: HashMap<&str, std::collections::HashSet<String>> =
        HashMap::new();
    for entry in &free_catalog.providers {
        let active: Vec<&str> = entry
            .models
            .iter()
            .filter(|model| model.status == "active")
            .map(|model| model.id.as_str())
            .collect();
        if active.is_empty() {
            continue;
        }
        for key in [Some(entry.id.as_str()), entry.id.strip_suffix("-free")]
            .into_iter()
            .flatten()
        {
            catalog_free_by_id
                .entry(key)
                .or_default()
                .extend(active.iter().map(|model| model.to_string()));
        }
    }
    let mut tiers = Vec::new();
    let mut by_category: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for p in catalog.as_array().map(|a| a.iter()).into_iter().flatten() {
        if p.get("freeTier").and_then(|v| v.as_bool()).unwrap_or(false) {
            let id = p.get("id").and_then(|v| v.as_str()).unwrap_or_default();
            let matching: Vec<_> = by_provider
                .get(id)
                .map(|group| group.iter().map(|(_, c)| *c).collect())
                .unwrap_or_default();
            let connected = matching.iter().any(|c| c.enabled);
            // A connection that has synced its authoritative model list drops the
            // static registry seeds (they would only repeat a synced id) while
            // keeping hand-declared and synced models; before a sync the seeds
            // are the only source.
            // Connected: visible models only (hidden excluded everywhere).
            let models = if matching.is_empty() {
                state.registry.models_for(id)
            } else if connected {
                state.models_for_provider_from(id, &matching)
            } else {
                Vec::new()
            };
            let slug = crate::registry::short_provider_slug(id);
            let catalog_free: std::collections::HashSet<String> =
                if matching.is_empty() {
                    let mut set = catalog_free_by_id.get(id).cloned().unwrap_or_default();
                    if slug != id {
                        if let Some(by_slug) = catalog_free_by_id.get(slug) {
                            set.extend(by_slug.iter().cloned());
                        }
                    }
                    set
                } else {
                    std::collections::HashSet::new()
                };
            let empty = std::collections::HashSet::new();
            let mut models = free_tier_models(
                &merged_free,
                id,
                models,
                if matching.is_empty() {
                    &catalog_free
                } else {
                    &empty
                },
            );
            // Exact-spelling matching above misses an alias-spelled
            // connection, whose hide still disables this row's
            // search surface; neither the registry seed nor the
            // free catalog may re-advertise it.
            if crate::search::SearchKind::for_provider(id).is_some()
                && state.model_is_hidden(id, "search")
            {
                models.retain(|m| !m.eq_ignore_ascii_case("search"));
            }
            *by_category
                .entry(
                    p.get("category")
                        .and_then(|v| v.as_str())
                        .unwrap_or("apikey")
                        .to_string(),
                )
                .or_default() += 1;
            tiers.push(serde_json::json!({
                "provider": id,
                "name": p.get("name"),
                "category": p.get("category"),
                "icon": p.get("icon"),
                "iconText": p.get("iconText"),
                "color": p.get("color"),
                "website": p.get("website"),
                "freeNote": p.get("freeNote"),
                "capabilityTags": tag_index.tags_visible(
                    id, Some(p), &models, None, !matching.is_empty()),
                "connected": connected,
                "enabledConnections": matching.iter().filter(|c| c.enabled).count(),
                "totalConnections": matching.len(),
                "models": models,
            }));
        }
    }
    tiers.sort_by(|a, b| {
        (b["connected"].as_bool().unwrap_or(false))
            .cmp(&a["connected"].as_bool().unwrap_or(false))
            .then_with(|| {
                a["provider"]
                    .as_str()
                    .unwrap_or_default()
                    .cmp(b["provider"].as_str().unwrap_or_default())
            })
    });
    let connected = tiers
        .iter()
        .filter(|t| t["connected"].as_bool().unwrap_or(false))
        .count();
    serde_json::json!({
        "summary": {
            "freeProviders": tiers.len(),
            "connected": connected,
            "byCategory": by_category,
        },
        "tiers": tiers,
        "headlineTokensPerMonth": null,
        "headlineReason": "the Rust build reports the free-tier catalog, never a summed pool-budget figure",
    })
}

/// `POST /v1/provider-connections/test-all` — probe every enabled connection.
pub async fn provider_connections_test_all(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let mut results = Vec::new();
    for stale in state.provider_connections.all_unmasked() {
        let Some(conn) = state.provider_connections.get(&stale.id) else {
            continue;
        };
        if !conn.enabled {
            continue;
        }
        // Same two gates as test-batch: admin tier, then the
        // literal-internal opt-in every caller owes.
        let skip_detail = if crate::server::admin::internal_connection_probe_gate(
            &state, &headers, &conn,
        )
        .is_err()
        {
            Some("internal provider connection not probed for an admin API key".to_string())
        } else if let Err(e) =
            crate::server::admin::literal_internal_base_dial_gate(&state, &conn)
        {
            Some(e.message)
        } else {
            None
        };
        if let Some(detail) = skip_detail {
            results.push(serde_json::json!({
                "id": conn.id, "provider": conn.provider, "ok": false,
                "skipped": true, "verdict": "inconclusive",
                "failureClass": "not_proven", "latency_ms": 0,
                "detail": detail,
            }));
            continue;
        }
        let (ok, latency, detail, verdict) =
            crate::server::admin::probe_connection(&state, &conn).await;
        if let Some(entry) = state.registry.get(&conn.provider) {
            crate::server::admin::record_test_verdict(
                &state,
                &conn,
                ok,
                &detail,
                verdict,
                entry.auth_type,
            );
        }
        results.push(serde_json::json!({
            "id": conn.id, "provider": conn.provider, "ok": ok, "verdict": verdict,
            "failureClass": if verdict == "valid_quota" { serde_json::json!("rate_limited") } else if verdict == "inconclusive" { serde_json::json!("not_proven") } else if ok { serde_json::Value::Null } else { serde_json::json!(crate::server::admin::classify_test_failure(crate::server::admin::status_from_detail(&detail), &detail)) },
            "latency_ms": latency, "detail": detail,
        }));
    }
    state.audit(
        "provider_connection.test_all",
        format!("{} probed", results.len()),
        true,
    );
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({ "results": results })),
    )
        .into_response()
}

/// `POST /v1/provider-connections/import` — bulk upsert from a JSON array
/// (parity: the original's "import from file").
pub async fn provider_connections_import(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let _gate = crate::server::admin::gate_apply_lock();
    let body: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => {
            return crate::errors::ApiError::new(400, format!("invalid JSON body: {e}")).into();
        }
    };
    let list = body
        .get("connections")
        .and_then(|c| c.as_array())
        .or_else(|| body.as_array())
        .cloned()
        .unwrap_or_default();
    let mut imported = 0usize;
    let mut errors = Vec::new();
    // Duplicate ids inside one payload: the second entry must not
    // silently overwrite the first while both count as imported.
    // (An id already in the store is restore/upsert semantics.)
    let mut seen_ids = std::collections::HashSet::new();
    for (i, item) in list.iter().enumerate() {
        match serde_json::from_value::<crate::server::providers_admin::ProviderConnection>(
            item.clone(),
        ) {
            Ok(mut conn) => {
                if conn.provider.is_empty() {
                    errors.push(serde_json::json!({"index": i, "error": "missing provider"}));
                    continue;
                }
                if let Some(oauth) = item.get("oauth") {
                    if let Err(e) = crate::server::admin::validate_oauth_write_shape(oauth) {
                        errors.push(serde_json::json!({"index": i, "error": e}));
                        continue;
                    }
                }
                if !conn.id.is_empty() && !seen_ids.insert(conn.id.clone()) {
                    errors.push(serde_json::json!({
                        "index": i,
                        "error": format!("duplicate connection id '{}' in import payload", conn.id),
                    }));
                    continue;
                }
                if conn.name.is_empty() {
                    conn.name = conn.provider.clone();
                }
                // Batch-add sends provider + name + key only, no id:
                // mint one per entry, or every key upserts over the
                // same empty id and only the last account survives
                // while `imported` still counts them all.
                if conn.id.is_empty() {
                    conn.id = format!("conn-{}", crate::server::security::random_id(8));
                }
                let is_new = state.provider_connections.get(&conn.id).is_none();
                if is_new {
                    // A new account of a custom provider inherits the
                    // sibling endpoint (custom_kind / base URL / ...)
                    // and hidden-model mask, exactly like single
                    // create; explicit fields in the entry win.
                    let requested_hidden = item
                        .get("hidden_models")
                        .or_else(|| item.get("hiddenModels"))
                        .and_then(|v| v.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|m| m.as_str().map(str::to_string))
                                .collect()
                        });
                    crate::server::admin::inherit_hidden_models(
                        &state,
                        &mut conn,
                        requested_hidden,
                    );
                    crate::server::admin::inherit_sibling_endpoint(&state, &mut conn);
                }
                // Same default as single create: an entry without the
                // flag is PublicOnly when new (a sibling's opt-in never
                // spreads) and keeps the stored opt-in only when the
                // same id already had it for the same endpoint.
                if conn.allow_internal.is_none() {
                    conn.allow_internal =
                        Some(state.provider_connections.get(&conn.id).is_some_and(|c| {
                            c.provider == conn.provider
                                && c.base_url == conn.base_url
                                && c.allow_internal_effective()
                        }));
                } else {
                    conn.allow_internal_inferred = false;
                }
                // Priority is local operator state stamped by reorder:
                // keep this gateway's rank for a known id, never import one.
                conn.priority = state
                    .provider_connections
                    .get(&conn.id)
                    .and_then(|existing| existing.priority);
                let before_conn = state.provider_connections.get(&conn.id);
                if let Err(e) = crate::server::admin::internal_arming_gate(
                    &state,
                    &headers,
                    before_conn.as_ref(),
                    &conn,
                ) {
                    errors.push(serde_json::json!({ "index": i, "error": e.message }));
                    continue;
                }
                if let Err(e) = crate::server::admin::free_lane_designation_gate(
                    &state,
                    &headers,
                    before_conn.as_ref(),
                    &conn,
                ) {
                    errors.push(serde_json::json!({ "index": i, "error": e.message }));
                    continue;
                }
                if let Err(e) = crate::server::admin::apply_connection(&state, &mut conn) {
                    errors.push(serde_json::json!({ "index": i, "error": e }));
                    continue;
                }
                let provider = conn.provider.clone();
                if let Err(e) = state.provider_connections.upsert(conn.clone()) {
                    errors.push(serde_json::json!({ "index": i, "error": e }));
                    continue;
                }
                crate::server::admin::refresh_account_pool(&state, &provider);
                // Bulk-add/import accounts start with no synced models,
                // exactly like a single create: kick the same immediate
                // sync or they sit model-less until the background cadence.
                crate::server::admin::spawn_connection_sync(&state, &headers, conn);
                imported += 1;
            }
            Err(e) => errors.push(serde_json::json!({"index": i, "error": e.to_string()})),
        }
    }
    state.audit(
        "provider_connection.import",
        format!("imported={imported}"),
        true,
    );
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({ "imported": imported, "errors": errors })),
    )
        .into_response()
}

/// A parsed `?range=` window for the analytics endpoints.
///
/// `all` (the default) is everything still on disk — bounded by the history
/// retention window, not by the request ring. `24h` / `7d` / `30d` (a bare
/// number means days, matching the Usage page's 1/7/all selector) are rolling
/// windows ending now, not calendar days: `range=1` is the last 24 hours.
#[derive(Clone)]
struct AnalyticsRange {
    /// Normalised label echoed back (`all`, `24h`, `7d`, …).
    label: String,
    /// Rolling window length; `None` for `all`.
    window_ms: Option<u128>,
    /// Day files to read: a rolling window spans one more calendar day than
    /// its length, and `all` must not stop at an arbitrary horizon.
    read_days: u64,
}

fn parse_analytics_range(raw: Option<&str>) -> Result<AnalyticsRange, String> {
    let invalid = || {
        format!(
            "invalid range {:?}: use all, <n>h (1-8760), or <n>d / <n> (1-365 days)",
            raw.unwrap_or_default()
        )
    };
    let Some(raw) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(AnalyticsRange {
            label: "all".into(),
            window_ms: None,
            read_days: 36_500,
        });
    };
    if raw.eq_ignore_ascii_case("all") {
        return Ok(AnalyticsRange {
            label: "all".into(),
            window_ms: None,
            read_days: 36_500,
        });
    }
    let lower = raw.to_ascii_lowercase();
    if let Some(hours) = lower.strip_suffix('h') {
        let hours: u64 = hours.parse().map_err(|_| invalid())?;
        if !(1..=8_760).contains(&hours) {
            return Err(invalid());
        }
        return Ok(AnalyticsRange {
            label: format!("{hours}h"),
            window_ms: Some(hours as u128 * 3_600_000),
            read_days: hours / 24 + 2,
        });
    }
    let days = lower.strip_suffix('d').unwrap_or(&lower);
    let days: u64 = days.parse().map_err(|_| invalid())?;
    if !(1..=365).contains(&days) {
        return Err(invalid());
    }
    Ok(AnalyticsRange {
        label: format!("{days}d"),
        window_ms: Some(days as u128 * 86_400_000),
        read_days: days + 1,
    })
}

/// One analytics row, borrowed: durable history records and ring
/// entries share this shape so aggregation folds over both without
/// cloning either into a Vec.
pub struct AnalyticsRow<'a> {
    pub ts_ms: u128,
    pub model: &'a str,
    pub combo: Option<&'a str>,
    pub combo_known: bool,
    pub routed_model: Option<&'a str>,
    pub provider: Option<&'a str>,
    pub account: Option<&'a str>,
    pub requester: Option<&'a str>,
    pub endpoint: &'a str,
    pub reasoning_effort: Option<&'a str>,
    pub client_ip: Option<&'a str>,
    pub status: u16,
    pub latency_ms: u64,
    pub tokens_saved: i64,
    pub compressed: bool,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub neurons: f64,
    pub stream: bool,
    pub selection_reason: Option<&'a str>,
    pub is_fallback: Option<bool>,
}

impl<'a> From<&'a crate::history::HistoryRecord> for AnalyticsRow<'a> {
    fn from(r: &'a crate::history::HistoryRecord) -> Self {
        Self {
            ts_ms: r.ts_ms,
            model: &r.model,
            combo: r.combo.as_deref(),
            combo_known: r.combo_known,
            routed_model: r.routed_model.as_deref(),
            provider: r.provider.as_deref(),
            account: r.account.as_deref(),
            requester: r.requester.as_deref(),
            endpoint: &r.endpoint,
            reasoning_effort: r.reasoning_effort.as_deref(),
            client_ip: r.client_ip.as_deref(),
            status: r.status,
            latency_ms: r.latency_ms,
            tokens_saved: r.tokens_saved,
            compressed: r.compressed,
            prompt_tokens: r.prompt_tokens,
            completion_tokens: r.completion_tokens,
            cache_read_tokens: r.cache_read_tokens,
            cache_write_tokens: r.cache_write_tokens,
            reasoning_tokens: r.reasoning_tokens,
            neurons: r.neurons,
            stream: r.stream,
            selection_reason: r.selection_reason.as_deref(),
            is_fallback: r.is_fallback,
        }
    }
}

impl<'a> From<&'a crate::state::RequestLogEntry> for AnalyticsRow<'a> {
    fn from(e: &'a crate::state::RequestLogEntry) -> Self {
        Self {
            ts_ms: e.ts_ms,
            model: &e.model,
            combo: e.combo.as_deref(),
            combo_known: e.combo_known,
            routed_model: e.routed_model.as_deref(),
            provider: e.provider.as_deref(),
            account: e.account.as_deref(),
            requester: e.requester.as_deref(),
            endpoint: &e.endpoint,
            reasoning_effort: e.reasoning_effort.as_deref(),
            client_ip: e.client_ip.as_deref(),
            status: e.status,
            latency_ms: e.latency_ms,
            tokens_saved: e.tokens_saved,
            compressed: e.compressed,
            prompt_tokens: e.prompt_tokens,
            completion_tokens: e.completion_tokens,
            cache_read_tokens: e.cache_read_tokens,
            cache_write_tokens: e.cache_write_tokens,
            reasoning_tokens: e.reasoning_tokens,
            neurons: e.neurons,
            stream: e.stream,
            selection_reason: e.selection_reason.as_deref(),
            is_fallback: e.is_fallback,
        }
    }
}

impl AnalyticsRow<'_> {
    fn to_entry(&self) -> crate::state::RequestLogEntry {
        crate::state::RequestLogEntry {
            id: String::new(),
            ts_ms: self.ts_ms,
            model: self.model.to_string(),
            combo: self.combo.map(str::to_string),
            combo_known: self.combo_known,
            routed_model: self.routed_model.map(str::to_string),
            provider: self.provider.map(str::to_string),
            account: self.account.map(str::to_string),
            requester: self.requester.map(str::to_string),
            api_key_id: None,
            endpoint: self.endpoint.to_string(),
            reasoning_effort: self.reasoning_effort.map(str::to_string),
            client_ip: self.client_ip.map(str::to_string),
            status: self.status,
            latency_ms: self.latency_ms,
            tokens_saved: self.tokens_saved,
            compressed: self.compressed,
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens,
            reasoning_tokens: self.reasoning_tokens,
            neurons: self.neurons,
            stream: self.stream,
            selection_reason: self.selection_reason.map(str::to_string),
            is_fallback: self.is_fallback,
            request_id: String::new(),
        }
    }

    fn twin_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.ts_ms.hash(&mut h);
        self.model.hash(&mut h);
        self.combo.hash(&mut h);
        self.combo_known.hash(&mut h);
        self.routed_model.hash(&mut h);
        self.provider.hash(&mut h);
        self.account.hash(&mut h);
        self.requester.hash(&mut h);
        self.endpoint.hash(&mut h);
        self.reasoning_effort.hash(&mut h);
        self.client_ip.hash(&mut h);
        self.status.hash(&mut h);
        self.latency_ms.hash(&mut h);
        self.tokens_saved.hash(&mut h);
        self.compressed.hash(&mut h);
        self.prompt_tokens.hash(&mut h);
        self.completion_tokens.hash(&mut h);
        self.cache_read_tokens.hash(&mut h);
        self.cache_write_tokens.hash(&mut h);
        self.reasoning_tokens.hash(&mut h);
        self.neurons.to_bits().hash(&mut h);
        self.stream.hash(&mut h);
        self.selection_reason.hash(&mut h);
        self.is_fallback.hash(&mut h);
        h.finish()
    }
}

/// Fold over an analytics window, oldest first: the durable SQLite
/// history plus any ring entries not yet flushed to it.
///
/// Neither source alone is complete. The ring forgets past its
/// capacity and on restart; the history writer flushes on a ~250ms
/// cadence, so the newest requests exist only in the ring. Merging
/// naively would double-count everything present in both, so ring
/// rows are matched against durable rows as a multiset on their
/// field hash (history round-trips every hashed field): a ring row
/// that consumes a durable twin is already counted, a leftover is
/// genuinely ring-only (unflushed, dropped line, or history
/// disabled). Identical duplicate requests still count correctly
/// because matching is by count, not by presence. `noLog` keys are
/// in neither source, as before.
///
/// Streaming: durable rows fold one at a time straight from SQLite
/// (twin hashes collected only for the tail overlapping the ring),
/// then ring-only rows fold. Nothing materialises the window --
/// the previous Vec-of-400k-entries version was ~600MB RSS and the
/// perf gate's stampede trigger. Aggregation must therefore be
/// order-independent across the durable/ring-only seam (sums,
/// counts, min/max all are; first-seen labels resolve durable-first).
///
/// Returns `(durable_count, ring_only_count)`.
fn analytics_fold(
    state: &AppState,
    range: &AnalyticsRange,
    now_ms: u128,
    fold: &mut dyn FnMut(&AnalyticsRow),
) -> (usize, usize) {
    let cutoff = range.window_ms.map(|w| now_ms.saturating_sub(w));
    let in_window = |ts_ms: u128| cutoff.is_none_or(|c| ts_ms >= c);

    let ring = state.request_log_snapshot(usize::MAX);
    let ring_oldest = ring.iter().map(|e| e.ts_ms).min();
    let mut durable_twins: HashMap<u64, usize> = HashMap::new();
    let mut durable_count = 0usize;
    state.for_each_recent_history(range.read_days, &mut |record| {
        let row = AnalyticsRow::from(record);
        if !in_window(row.ts_ms) {
            return;
        }
        durable_count += 1;
        if ring_oldest.is_some_and(|oldest| row.ts_ms >= oldest) {
            *durable_twins.entry(row.twin_key()).or_insert(0) += 1;
        }
        fold(&row);
    });

    let mut ring_only = 0usize;
    for e in &ring {
        if !in_window(e.ts_ms) {
            continue;
        }
        let row = AnalyticsRow::from(e);
        let twin = durable_twins
            .get_mut(&row.twin_key())
            .filter(|count| **count > 0);
        match twin {
            Some(count) => *count -= 1,
            None => {
                ring_only += 1;
                fold(&row);
            }
        }
    }
    (durable_count, ring_only)
}

/// Collecting wrapper over [`analytics_fold`], for tests. Production
/// callers fold directly and never materialise the window.
#[cfg(test)]
fn analytics_entries(
    state: &AppState,
    range: &AnalyticsRange,
    now_ms: u128,
) -> (Vec<crate::state::RequestLogEntry>, usize, usize) {
    let mut entries = Vec::new();
    let (durable, ring_only) = analytics_fold(state, range, now_ms, &mut |row| {
        entries.push(row.to_entry());
    });
    entries.sort_by_key(|e| e.ts_ms);
    (entries, durable, ring_only)
}

/// `GET /v1/usage/analytics[?range=all|24h|7d|30d|…]` — the Usage page
/// aggregate over durable history (see [`analytics_entries`]), not just the
/// request ring. Mirrors the original's `/api/usage/analytics` response
/// shape (summary / dailyTrend / activityMap / byModel / byProvider /
/// byApiKey / weekly* / errorBreakdown). No fabricated metrics: history
/// rows carry one final status per request and no fallback/attempt
/// event, so the old `fallbackCount` (which merely counted errors) is
/// `summary.errorCount`, and the hardcoded `byServiceTier` row
/// ("standard", savings 0) is removed. `byModel` is keyed by
/// provider+model, `summary.uniqueProviders` is the honest name for the
/// provider count, `uniqueAccounts` is distinct provider+account pairs
/// (null account = `unattributedRequests`),
/// and `errorBreakdown` names every error status `http_<status>`,
/// 5xx included. No USD cost is
/// reported: `summary.totalCost` and the per-day/model/provider `cost`
/// fields were hardcoded 0, so they are removed rather than computed —
/// absence is honest, 0 was not (Pedro does not want a cost card).
/// `byApiKey[].cost` is the exception: it is each key's tracked lifetime
/// spend, kept and labelled via `byApiKeyScope: "lifetime"` because
/// history carries the key's display name, not its id, so it cannot be
/// windowed. `range: "all"` means everything still retained on disk;
/// `source.retentionDays` says how far that reaches.
pub async fn usage_analytics(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let q = Query::from_uri(&uri);
    let range = match parse_analytics_range(q.get("range")) {
        Ok(range) => range,
        Err(e) => return crate::errors::ApiError::new(400, e).into(),
    };
    let cache_key = format!("usage-analytics:{}", range.label);
    let now_ms = crate::server::security::now_ms();
    let body = cached_dashboard_body(state, cache_key, &ANALYTICS_COMPUTE_LOCK, move |st| {
        usage_analytics_body(st, &range, now_ms)
    })
    .await;
    cached_json(body)
}

type AnalyticsByModel = std::collections::BTreeMap<
    String,
    std::collections::BTreeMap<String, (u64, u64, u64, u64, u128, u64)>,
>;

#[derive(Default)]
struct AnalyticsAcc {
    prompt: u64,
    completion: u64,
    failed_estimated_prompt: u64,
    requesters: std::collections::BTreeSet<String>,
    accounts: std::collections::BTreeSet<String>,
    unattributed: u64,
    ok: u64,
    lat_sum: u64,
    error_count: u64,
    models: std::collections::BTreeSet<String>,
    providers: std::collections::BTreeSet<String>,
    daily: std::collections::BTreeMap<i64, (u64, u64, u64, u64)>,
    activity: std::collections::BTreeMap<i64, u64>,
    by_model: AnalyticsByModel,
    by_provider: std::collections::BTreeMap<String, (u64, u64, u64, u64, u64, u128)>,
    errors: std::collections::BTreeMap<String, u64>,
    weekly_tokens: [u64; 7],
    weekly_counts: [u64; 7],
    first_ts: Option<u128>,
    last_ts: Option<u128>,
}

impl AnalyticsAcc {
    fn add_row(&mut self, e: &AnalyticsRow) {
        let counted_prompt = if e.status < 400 { e.prompt_tokens } else { 0 };
        let counted_completion = if e.status < 400 {
            e.completion_tokens
        } else {
            0
        };
        if e.status >= 400 {
            self.failed_estimated_prompt += e.prompt_tokens;
        }
        self.prompt += counted_prompt;
        self.completion += counted_completion;
        let total = counted_prompt + counted_completion;
        if let Some(requester) = e.requester {
            if requester != "master key" && requester != "dashboard operator" {
                self.requesters.insert(requester.to_string());
            }
        }
        match e.account {
            Some(account) if !account.is_empty() => {
                self.accounts.insert(format!(
                    "{}\u{1f}{account}",
                    e.provider.unwrap_or("(unrouted)")
                ));
            }
            _ => self.unattributed += 1,
        }
        if e.status < 400 {
            self.ok += 1;
        } else {
            // Every error status names itself, 5xx included: lumping
            // server errors into "unclassified" hid exactly the class
            // the breakdown exists to show.
            *self.errors.entry(format!("http_{}", e.status)).or_insert(0) += 1;
            self.error_count += 1;
        }
        self.lat_sum += e.latency_ms;
        // Key the breakdown by what actually served. A combo request logs its
        // combo name in `model`, so keying by `model` put all a combo's
        // traffic under one fake model — the same symptom the log/CSV split
        // fixed for those views.
        // Borrow keys; clone only on first sight of a model/provider. At
        // 283k entries the per-row clones dominated this loop.
        // Legacy passthrough rows label the model
        // `provider/files/<raw id>`; template before grouping or
        // every id mints its own byModel row. Fast path keeps the
        // borrowed key for ordinary model names.
        let served_raw: &str = e.routed_model.unwrap_or(e.model);
        let served_owned: String;
        let served: &str = if ["/batches/", "/files/", "/videos/", "/uploads/"]
            .iter()
            .any(|p| served_raw.contains(p))
        {
            served_owned = crate::state::model_label(served_raw);
            &served_owned
        } else {
            served_raw
        };
        if !self.models.contains(served) {
            self.models.insert(served.to_string());
        }
        let provider: &str = e.provider.unwrap_or("(unrouted)");
        if !self.providers.contains(provider) {
            self.providers.insert(provider.to_string());
        }
        let day = (e.ts_ms / 86_400_000) as i64;
        let d = self.daily.entry(day).or_insert((0, 0, 0, 0));
        d.0 += 1;
        d.1 += counted_prompt;
        d.2 += counted_completion;
        d.3 += total;
        *self.activity.entry(day).or_insert(0) += total;
        if !self.by_model.contains_key(provider) {
            self.by_model
                .insert(provider.to_string(), Default::default());
        }
        let provider_models = self.by_model.get_mut(provider).expect("just inserted");
        if !provider_models.contains_key(served) {
            provider_models.insert(served.to_string(), (0, 0, 0, 0, e.ts_ms, 0));
        }
        let m = provider_models.get_mut(served).expect("just inserted");
        m.0 += 1;
        m.1 += counted_prompt;
        m.2 += counted_completion;
        m.3 += total;
        m.4 = m.4.max(e.ts_ms);
        // True mean below: (avg + next) / 2 is an exponential decay that
        // weights the last request at 50%, not an average.
        m.5 += e.latency_ms;
        if !self.by_provider.contains_key(provider) {
            self.by_provider
                .insert(provider.to_string(), (0, 0, 0, 0, 0, e.ts_ms));
        }
        let p = self.by_provider.get_mut(provider).expect("just inserted");
        p.0 += 1;
        p.1 += counted_prompt;
        p.2 += counted_completion;
        p.3 += total;
        p.4 += e.latency_ms;
        p.5 = p.5.max(e.ts_ms);
        let wd = weekday_index(e.ts_ms);
        self.weekly_tokens[wd] += total;
        self.weekly_counts[wd] += 1;
        self.first_ts = Some(self.first_ts.map_or(e.ts_ms, |v| v.min(e.ts_ms)));
        self.last_ts = Some(self.last_ts.map_or(e.ts_ms, |v| v.max(e.ts_ms)));
    }

    fn add_group(&mut self, g: &crate::history::AnalyticsGroup) {
        let counted_prompt = if g.status < 400 { g.prompt_tokens } else { 0 };
        let counted_completion = if g.status < 400 {
            g.completion_tokens
        } else {
            0
        };
        if g.status >= 400 {
            self.failed_estimated_prompt += g.prompt_tokens;
        }
        self.prompt += counted_prompt;
        self.completion += counted_completion;
        let total = counted_prompt + counted_completion;
        if let Some(requester) = &g.requester {
            if requester != "master key" && requester != "dashboard operator" {
                self.requesters.insert(requester.clone());
            }
        }
        match &g.account {
            Some(account) if !account.is_empty() => {
                self.accounts
                    .insert(format!("{}\u{1f}{account}", g.provider));
            }
            _ => self.unattributed += g.requests,
        }
        if g.status < 400 {
            self.ok += g.requests;
        } else {
            *self.errors.entry(format!("http_{}", g.status)).or_insert(0) += g.requests;
            self.error_count += g.requests;
        }
        self.lat_sum += g.latency_sum;
        self.models.insert(g.served_model.clone());
        self.providers.insert(g.provider.clone());
        let d = self.daily.entry(g.day).or_insert((0, 0, 0, 0));
        d.0 += g.requests;
        d.1 += counted_prompt;
        d.2 += counted_completion;
        d.3 += total;
        *self.activity.entry(g.day).or_insert(0) += total;
        let m = self
            .by_model
            .entry(g.provider.clone())
            .or_default()
            .entry(g.served_model.clone())
            .or_insert((0, 0, 0, 0, g.last_ts_ms, 0));
        m.0 += g.requests;
        m.1 += counted_prompt;
        m.2 += counted_completion;
        m.3 += total;
        m.4 = m.4.max(g.last_ts_ms);
        m.5 += g.latency_sum;
        let p = self
            .by_provider
            .entry(g.provider.clone())
            .or_insert((0, 0, 0, 0, 0, g.last_ts_ms));
        p.0 += g.requests;
        p.1 += counted_prompt;
        p.2 += counted_completion;
        p.3 += total;
        p.4 += g.latency_sum;
        p.5 = p.5.max(g.last_ts_ms);
        let wd = ((g.day + 4).rem_euclid(7)) as usize;
        self.weekly_tokens[wd] += total;
        self.weekly_counts[wd] += g.requests;
        self.first_ts = Some(
            self.first_ts
                .map_or(g.first_ts_ms, |v| v.min(g.first_ts_ms)),
        );
        self.last_ts = Some(self.last_ts.map_or(g.last_ts_ms, |v| v.max(g.last_ts_ms)));
    }
}

fn analytics_acc_sql(
    state: &AppState,
    range: &AnalyticsRange,
    now_ms: u128,
) -> Option<(AnalyticsAcc, usize, usize)> {
    let cutoff = range.window_ms.map(|w| now_ms.saturating_sub(w));
    let ring = state.request_log_snapshot(usize::MAX);
    let ring_oldest = ring.iter().map(|e| e.ts_ms).min();
    let tail_limit = ring.len().saturating_mul(4).saturating_add(4096);
    let (groups, tail) =
        state.analytics_snapshot(range.read_days, cutoff, ring_oldest, tail_limit)?;
    let mut acc = AnalyticsAcc::default();
    let mut durable_count = 0usize;
    for g in &groups {
        durable_count += g.requests as usize;
        acc.add_group(g);
    }
    let mut durable_twins: HashMap<u64, usize> = HashMap::new();
    for record in &tail {
        *durable_twins
            .entry(AnalyticsRow::from(record).twin_key())
            .or_insert(0) += 1;
    }
    let mut ring_only = 0usize;
    for e in &ring {
        if cutoff.is_some_and(|c| e.ts_ms < c) {
            continue;
        }
        let row = AnalyticsRow::from(e);
        let twin = durable_twins
            .get_mut(&row.twin_key())
            .filter(|count| **count > 0);
        match twin {
            Some(count) => *count -= 1,
            None => {
                ring_only += 1;
                acc.add_row(&row);
            }
        }
    }
    Some((acc, durable_count, ring_only))
}

fn usage_analytics_body(
    state: &AppState,
    range: &AnalyticsRange,
    now_ms: u128,
) -> serde_json::Value {
    let (acc, durable_count, ring_only_count) = match analytics_acc_sql(state, range, now_ms) {
        Some(done) => done,
        None => {
            let mut acc = AnalyticsAcc::default();
            let (durable, ring_only) =
                analytics_fold(state, range, now_ms, &mut |e| acc.add_row(e));
            (acc, durable, ring_only)
        }
    };
    let AnalyticsAcc {
        prompt,
        completion,
        failed_estimated_prompt,
        requesters,
        accounts,
        unattributed,
        ok,
        lat_sum,
        error_count,
        models,
        providers,
        daily,
        activity,
        by_model,
        by_provider,
        errors,
        weekly_tokens,
        weekly_counts,
        first_ts,
        last_ts,
    } = acc;

    let total_requests = (durable_count + ring_only_count) as u64;
    let total_tokens = prompt + completion;
    let enabled_api_keys = state
        .api_keys
        .list()
        .iter()
        .filter(|k| k.is_active_at(now_ms))
        .count();
    let summary = serde_json::json!({
        "totalRequests": total_requests,
        "promptTokens": prompt,
        "completionTokens": completion,
        "totalTokens": total_tokens,
        // Distinct provider+model pairs, matching the byModel rows.
        "uniqueModels": by_model.values().map(|m| m.len()).sum::<usize>(),
        "uniqueProviders": providers.len(),
        "uniqueAccounts": accounts.len(),
        "unattributedRequests": unattributed,
        "enabledApiKeys": enabled_api_keys,
        "uniqueApiKeys": requesters.len(),
        "uniqueApiKeysScope": "distinct api-key requester names with at least one event in window",
        "failedEstimatedPromptTokens": failed_estimated_prompt,
        "tokenScope": "promptTokens/completionTokens/totalTokens count successful requests only; failed estimated prompt tokens are separate",
        "successfulRequests": ok,
        "successRatePct": if total_requests > 0 { ((ok as f64 / total_requests as f64) * 10000.0).round() / 100.0 } else { 0.0 },
        "avgLatencyMs": lat_sum.checked_div(total_requests).unwrap_or(0),
        "firstRequest": first_ts.map(iso_from_ms),
        "lastRequest": last_ts.map(iso_from_ms),
        "errorCount": error_count,
    });

    let daily_trend: Vec<serde_json::Value> = daily
        .iter()
        .map(|(day, (req, pt, ct, tt))| {
            serde_json::json!({
                "date": day_key((*day as u128) * 86_400_000), "requests": req, "promptTokens": pt,
                "completionTokens": ct, "totalTokens": tt,
            })
        })
        .collect();
    let activity: std::collections::BTreeMap<String, u64> = activity
        .into_iter()
        .map(|(day, total)| (day_key((day as u128) * 86_400_000), total))
        .collect();

    let model_rows: Vec<serde_json::Value> = by_model
        .iter()
        .flat_map(|(provider, provider_models)| {
            provider_models.iter().map(move |(model, (req, pt, ct, tt, last, lat_sum))| {
                serde_json::json!({
                    "model": model, "provider": provider, "requests": req,
                    "promptTokens": pt, "completionTokens": ct, "totalTokens": tt,
                    "avgLatencyMs": lat_sum.checked_div(*req).unwrap_or(0), "lastUsed": iso_from_ms(*last),
                })
            })
        })
        .collect();
    let provider_rows: Vec<serde_json::Value> = by_provider
        .iter()
        .map(|(provider, (req, pt, ct, tt, lat_sum, last))| {
            serde_json::json!({
                "provider": provider, "requests": req, "promptTokens": pt,
                "completionTokens": ct, "totalTokens": tt,
                "avgLatencyMs": lat_sum.checked_div(*req).unwrap_or(0), "lastUsed": iso_from_ms(*last),
            })
        })
        .collect();
    let key_rows: Vec<serde_json::Value> = state
        .api_keys
        .list()
        .iter()
        .map(|k| {
            serde_json::json!({
                "apiKeyId": k.id, "name": k.name, "requests": k.total_requests,
                "lastUsed": k.last_used_at_ms.map(iso_from_ms), "cost": k.cost_usd,
            })
        })
        .collect();
    let error_rows: Vec<serde_json::Value> = errors
        .iter()
        .map(|(k, v)| serde_json::json!({"errorType": k, "count": v}))
        .collect();
    let weekdays = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let weekly_pattern: Vec<serde_json::Value> = weekdays
        .iter()
        .enumerate()
        .map(|(i, d)| {
            serde_json::json!({
                "day": d,
                "avgTokens": weekly_tokens[i].checked_div(weekly_counts[i]).unwrap_or(0),
                "totalTokens": weekly_tokens[i],
            })
        })
        .collect();

    let body = serde_json::json!({
            "summary": summary,
            "dailyTrend": daily_trend,
            "activityMap": activity,
            "byModel": model_rows,
            "byProvider": provider_rows,
            "byApiKey": key_rows,
            "weeklyPattern": weekly_pattern,
            "weeklyTokens": weekly_tokens.to_vec(),
            "weeklyCounts": weekly_counts.to_vec(),
            "modelNames": models.iter().cloned().collect::<Vec<_>>(),
            "errorBreakdown": error_rows,
            "range": range.label,
            "windowStart": range.window_ms.map(|w| iso_from_ms(now_ms.saturating_sub(w))),
            "windowEnd": iso_from_ms(now_ms),
            // historyDropped: records the writer dropped this
            // process lifetime — analytics totals undercount by
            // that much, and the payload must say so instead of
            // presenting a silently short total as exact.
            "source": { "durable": durable_count, "ringOnly": ring_only_count, "retentionDays": state.history_stats().retention_days, "historyDropped": state.history_stats().dropped },
            "byApiKeyScope": "lifetime",
    });
    body
}

fn day_key(ts_ms: u128) -> String {
    let secs = (ts_ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn weekday_index(ts_ms: u128) -> usize {
    // 1970-01-01 was a Thursday (index 4 with Sun = 0)
    let days = (ts_ms / 1000) as i64 / 86_400;
    ((days + 4).rem_euclid(7)) as usize
}

fn iso_from_ms(ts_ms: u128) -> String {
    let secs = (ts_ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Days since the Unix epoch → (year, month, day) (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    crate::time::civil_from_days(z)
}

/// `GET /v1/combos/managed` — config combos + dashboard-managed combos, tagged
/// with the category the Combos page filters on.
pub async fn combos_managed(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({ "combos": managed_combos_body(&state) })),
    )
        .into_response()
}

/// The managed-combo list the Combos page, its editor, and its JSON
/// export all hydrate from. Every stored field the editor can edit must
/// be emitted here: a field left out hydrates as empty and the next save
/// writes that emptiness back over the stored value (tags did exactly
/// that — config combos emitted `"tags": []`, managed ones omitted it).
fn managed_combos_body(state: &AppState) -> Vec<serde_json::Value> {
    // One keyed-provider snapshot for the whole listing; each combo
    // still resolves under its own fresh expansion budget.
    let connected = crate::server::models::connected_provider_ids(state);
    let mut out: Vec<serde_json::Value> = state
        .config
        .combos
        .iter()
        .map(|c| {
            let strategy = c
                .strategy
                .clone()
                .unwrap_or_else(|| state.default_combo_strategy());
            let (supports_vision, supports_pdf, context_length) =
                crate::server::models::combo_summary_in(state, &c.name, &connected);
            serde_json::json!({
                "id": format!("config:{}", c.name),
                "name": c.name,
                "strategy": strategy,
                "providers": c.providers,
                "models": c.models,
                "enabled": true,
                "source": "config",
                "category": if crate::router::combo::is_deterministic_strategy(&strategy) { "deterministic" } else { "smart" },
                "tags": [],
                "description": c.description,
                "max_retries": c.max_retries,
                "retry_delay_ms": c.retry_delay_ms,
                "failover_on_429": c.failover_on_429.unwrap_or(true),
                "supportsVision": supports_vision,
                "supportsPdf": supports_pdf,
                "modalities": if supports_pdf { serde_json::json!(["text", "image", "pdf"]) } else if supports_vision { serde_json::json!(["text", "image"]) } else { serde_json::json!(["text"]) },
                "contextLength": context_length,
                "contextWindow": context_length,
            })
        })
        .collect();
    for c in state.combos.list() {
        let strategy = c
            .strategy
            .clone()
            .unwrap_or_else(|| state.default_combo_strategy());
        let (supports_vision, supports_pdf, context_length) =
            crate::server::models::combo_summary_in(state, &c.name, &connected);
        out.push(serde_json::json!({
            "id": c.id, "name": c.name, "strategy": strategy,
            "providers": c.providers, "models": c.models, "enabled": c.enabled,
            // The step list the editor hydrates from (steps.ts@v3.8.55).
            "targets": c.targets,
            "tags": c.tags,
            "source": "managed",
            "category": if crate::router::combo::is_deterministic_strategy(&strategy) { "deterministic" } else { "smart" },
            "description": c.description,
            "max_retries": c.max_retries,
            "retry_delay_ms": c.retry_delay_ms,
            "failover_on_429": c.failover_on_429,
            "supportsVision": supports_vision,
            "supportsPdf": supports_pdf,
            "modalities": if supports_pdf { serde_json::json!(["text", "image", "pdf"]) } else if supports_vision { serde_json::json!(["text", "image"]) } else { serde_json::json!(["text"]) },
            "contextLength": context_length,
            "contextWindow": context_length,
        }));
    }
    out
}

/// Step targets naming a provider this gateway does not know (not a
/// registered provider, not another combo, not an `auto/*` router).
/// Such a combo is still stored — pre-provisioning a chain before
/// adding the provider, and importing one from another install, are
/// legitimate — but it resolves to nothing until the provider
/// exists, so the save response must say so instead of a bare 201
/// that reads as "this works".
fn unknown_combo_target_warnings(
    state: &AppState,
    combo: &crate::server::combos_admin::ManagedCombo,
) -> Vec<String> {
    let mut specs: Vec<String> = combo.targets.iter().map(|t| t.target.clone()).collect();
    if specs.is_empty() {
        // Legacy spelling: `providers` are the targets; `models` are
        // model names the combo claims, not targets.
        specs.extend(combo.providers.iter().cloned());
    }
    let combo_names: std::collections::HashSet<String> =
        state.combos.list().into_iter().map(|c| c.name).collect();
    let mut warnings = Vec::new();
    let mut warned = std::collections::HashSet::new();
    for spec in specs
        .into_iter()
        .take(crate::server::combos_admin::MAX_COMBO_TARGETS)
    {
        let spec = spec.trim();
        let bare = spec
            .rsplit_once('=')
            .map(|(head, _)| head)
            .filter(|head| !head.is_empty())
            .unwrap_or(spec);
        let bare = bare.strip_prefix("combo/").unwrap_or(bare);
        let head = bare.split('/').next().unwrap_or(bare);
        if head.is_empty()
            || crate::server::combos_admin::is_reserved_combo_name(bare)
            || state.registry.contains(head)
            || combo_names.contains(bare)
            || state.config.combos.iter().any(|c| c.name == bare)
        {
            continue;
        }
        if warned.insert(head.to_string()) {
            warnings.push(format!(
                "target '{spec}' names unknown provider/combo '{head}'; it will not resolve until that provider or combo exists"
            ));
        }
    }
    warnings
}

/// Internal-routing gate for combo writes: a changed combo that
/// touches an internal connection/provider before or after (or is
/// referenced by an internal-touching combo/alias) is operator
/// tier; public-only combos and byte-identical re-saves stay
/// admin-automatable.
#[allow(clippy::result_large_err)]
pub(crate) fn combo_write_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    before: Option<&crate::server::combos_admin::ManagedCombo>,
    after: Option<&crate::server::combos_admin::ManagedCombo>,
) -> Result<(), crate::errors::ApiError> {
    let changed = match (before, after) {
        (Some(b), Some(a)) => {
            let mut a = a.clone();
            if a.id.is_empty() {
                a.id = b.id.clone();
            }
            a.created_at_ms = b.created_at_ms;
            if !a.targets.is_empty() {
                a.providers = a.member_specs();
            }
            serde_json::to_value(b).ok() != serde_json::to_value(&a).ok()
        }
        (None, None) => false,
        _ => true,
    };
    if !changed {
        return Ok(());
    }
    // The name itself is a routing claim: a combo named for an
    // internal bare model, provider, or config combo is claimed
    // first by the router and reroutes that name to its targets,
    // even when every target is public.
    let name_shadows = |c: &crate::server::combos_admin::ManagedCombo| {
        let normalized = crate::server::admin::normalize_model_spec(&c.name);
        c.enabled
            && (!c.providers.is_empty() || !c.targets.is_empty())
            && (crate::server::admin::model_spec_touches_internal(state, &c.name)
                // Managed combos win over config combos, provider
                // ids and aliases: claiming any of those names is
                // operator-config sabotage even if public. Judged
                // on the normalized name: `llama-local[1m]` claims
                // the `llama-local` request.
                || state.config.combos.iter().any(|other| {
                    crate::server::admin::normalize_model_spec(&other.name)
                        == normalized
                })
                || state.registry.contains(&normalized)
                // Any spelling alias resolution could claim is
                // sabotage prevention (combo names route exact-only).
                || crate::server::admin::spec_spellings(&c.name)
                    .iter()
                    .any(|sp| state.model_aliases.resolve(sp).is_some()))
    };
    let touches = before.is_some_and(|c| {
        crate::server::admin::combo_touches_internal(state, c)
            || name_shadows(c)
            || crate::server::admin::combo_name_referenced_by_internal(state, &c.name, &c.id)
    }) || after.is_some_and(|c| {
        crate::server::admin::combo_touches_internal(state, c)
            || name_shadows(c)
            || crate::server::admin::combo_name_referenced_by_internal(
                state,
                &c.name,
                before.map(|b| b.id.as_str()).unwrap_or(&c.id),
            )
    });
    crate::server::admin::internal_routing_gate(
        state,
        headers,
        touches,
        "changing routing for an internal provider connection",
    )
}

/// `POST /v1/combos/managed` — create/update a dashboard combo.
pub async fn combos_upsert(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    // Reject fields the gateway does not honour (concurrency, per-step
    // timeouts, …) instead of silently dropping them: a saved control
    // that does nothing is worse than a 400 that says so.
    let mut parsed_value = serde_json::from_slice::<serde_json::Value>(&bytes).ok();
    if let Some(value) = parsed_value.as_mut() {
        if let Err(message) = crate::server::combos_admin::canonicalize_combo_aliases(value) {
            return crate::errors::ApiError::new(400, message).into();
        }
    }
    // Distinguish "tags omitted" from "tags cleared": an omitting save
    // keeps the stored tags instead of wiping them (see ComboStore).
    let tags_present = parsed_value
        .as_ref()
        .is_some_and(|value| value.get("tags").is_some());
    if let Some(value) = &parsed_value {
        let unknown = crate::server::combos_admin::unknown_combo_fields(value);
        if !unknown.is_empty() {
            return crate::errors::ApiError::new(
                400,
                format!(
                    "unknown combo field(s): {} (the gateway does not honour them; remove them instead of saving a control that does nothing)",
                    unknown.join(", ")
                ),
            )
            .into();
        }
    }
    let mut combo: crate::server::combos_admin::ManagedCombo = match parsed_value
        .map(serde_json::from_value)
        .unwrap_or_else(|| serde_json::from_slice(&bytes))
    {
        Ok(c) => c,
        Err(e) => return crate::errors::ApiError::new(400, format!("invalid combo: {e}")).into(),
    };
    if let Err(message) = crate::server::combos_admin::validate_combo(&combo) {
        return crate::errors::ApiError::new(400, message).into();
    }
    if let Err(message) = crate::server::combos_admin::validate_combo_pins(
        &combo,
        |pin| {
            state
                .provider_connections
                .get(pin)
                .map(|connection| connection.provider)
        },
        |provider| state.registry.contains(provider),
    ) {
        return crate::errors::ApiError::new(400, message).into();
    }
    combo.name = combo.name.trim().to_string();
    let _gate = crate::server::admin::gate_apply_lock();
    state.combos.preserve_omitted_tags(&mut combo, tags_present);
    let existing = if combo.id.is_empty() {
        state.combos.get(&combo.name)
    } else {
        state.combos.get(&combo.id)
    };
    if let Err(e) = combo_write_gate(&state, &headers, existing.as_ref(), Some(&combo)) {
        return e.into();
    }
    let saved = match state.combos.try_upsert(combo) {
        Ok(saved) => saved,
        Err(crate::server::combos_admin::ComboUpsertError::DuplicateName(e)) => {
            state.audit("combo.upsert", "duplicate name", false);
            return crate::errors::ApiError::new(409, e).into();
        }
        Err(crate::server::combos_admin::ComboUpsertError::Invalid(e)) => {
            state.audit("combo.upsert", "invalid combo", false);
            return crate::errors::ApiError::new(400, e).into();
        }
        Err(e) => {
            state.audit("combo.upsert", "persist failed", false);
            return crate::errors::ApiError::new(500, e.to_string()).into();
        }
    };
    // Echo the expanded step list: a step may name another combo or an
    // `auto/*` virtual combo, and the operator needs to see what that resolves
    // to right now (an empty list means every step was unknown or hidden).
    state.invalidate_models_cache();
    let resolved_candidates = {
        let _preview = crate::router::combo::PreviewGuard::enter();
        crate::router::combo::resolve_candidates(&state, &saved.name)
    };
    let expansion_truncated = resolved_candidates
        .iter()
        .any(|candidate| candidate.expansion_truncated);
    let resolved: Vec<String> = resolved_candidates
        .iter()
        .map(|candidate| format!("{}/{}", candidate.provider, candidate.model))
        .collect();
    state.audit("combo.upsert", format!("name={}", saved.name), true);
    let warnings = unknown_combo_target_warnings(&state, &saved);
    (
        StatusCode::CREATED,
        axum::Json(serde_json::json!({ "combo": saved, "resolved": resolved, "expansionTruncated": expansion_truncated, "warnings": warnings })),
    )
        .into_response()
}

/// `PATCH /v1/combos/managed/{id}` — merge the supplied fields into
/// a managed combo (toggle, rename, reorder `targets`, retag, …).
///
/// This used to honour only `enabled` and answer 200 `{ok:true}` for
/// everything else: a reorder or rename PATCH silently did nothing,
/// and a PATCH against a nonexistent id without `enabled` also
/// "succeeded". Now every known field applies, unknown fields are a
/// 400, an empty patch is a 400, and a missing combo is a 404.
pub async fn combos_patch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    bytes: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let mut patch: serde_json::Value = match crate::parse_json_object_body(&bytes) {
        Ok(patch) => patch,
        Err(e) => return crate::errors::ApiError::new(400, e).into(),
    };
    if let Err(message) = crate::server::combos_admin::canonicalize_combo_aliases(&mut patch) {
        return crate::errors::ApiError::new(400, message).into();
    }
    let Some(patch_object) = patch.as_object() else {
        return crate::errors::ApiError::new(400, "combo patch must be a JSON object").into();
    };
    if patch_object.is_empty() {
        return crate::errors::ApiError::new(
            400,
            "combo patch is empty; name at least one field to change",
        )
        .into();
    }
    let unknown = crate::server::combos_admin::unknown_combo_fields(&patch);
    if !unknown.is_empty() {
        return crate::errors::ApiError::new(
            400,
            format!(
                "unknown combo field(s): {} (the gateway does not honour them; remove them instead of saving a control that does nothing)",
                unknown.join(", ")
            ),
        )
        .into();
    }
    // The id in the path is the identity; a body id naming a
    // different combo is a caller mistake, not a move.
    if let Some(body_id) = patch.get("id").and_then(|v| v.as_str()) {
        if !body_id.is_empty() && body_id != id {
            return crate::errors::ApiError::new(
                400,
                format!("combo patch id '{body_id}' does not match path id '{id}'"),
            )
            .into();
        }
    }
    let _gate = crate::server::admin::gate_apply_lock();
    let Some(existing) = state.combos.get(&id) else {
        return crate::errors::ApiError::new(404, "combo not found (config combos are read-only)")
            .into();
    };
    // Merge top-level fields onto the stored combo, then run the
    // same validation + pin checks as a full save, so a PATCH can
    // never store a shape POST would refuse.
    let mut merged = match serde_json::to_value(&existing) {
        Ok(value) => value,
        Err(e) => {
            return crate::errors::ApiError::new(500, format!("combo serialise failed: {e}")).into();
        }
    };
    if let Some(merged_object) = merged.as_object_mut() {
        for (key, value) in patch_object {
            if key != "id" {
                merged_object.insert(key.clone(), value.clone());
            }
        }
        // Legacy `providers` patch without `targets`: the stored
        // structured steps would otherwise win in normalize() and
        // the patch would silently do nothing. The caller named the
        // member list in legacy spelling, so it replaces the steps.
        if patch_object.contains_key("providers") && !patch_object.contains_key("targets") {
            merged_object.insert("targets".to_string(), serde_json::json!([]));
        }
    }
    let mut combo: crate::server::combos_admin::ManagedCombo = match serde_json::from_value(merged)
    {
        Ok(combo) => combo,
        Err(e) => {
            return crate::errors::ApiError::new(400, format!("invalid combo patch: {e}")).into();
        }
    };
    combo.id = existing.id.clone();
    combo.created_at_ms = existing.created_at_ms;
    if let Err(message) = crate::server::combos_admin::validate_combo(&combo) {
        return crate::errors::ApiError::new(400, message).into();
    }
    if let Err(message) = crate::server::combos_admin::validate_combo_pins(
        &combo,
        |pin| {
            state
                .provider_connections
                .get(pin)
                .map(|connection| connection.provider)
        },
        |provider| state.registry.contains(provider),
    ) {
        return crate::errors::ApiError::new(400, message).into();
    }
    combo.name = combo.name.trim().to_string();
    if let Err(e) = combo_write_gate(&state, &headers, Some(&existing), Some(&combo)) {
        return e.into();
    }
    let saved = match state.combos.try_upsert(combo) {
        Ok(saved) => saved,
        Err(crate::server::combos_admin::ComboUpsertError::DuplicateName(e)) => {
            state.audit("combo.patch", "duplicate name", false);
            return crate::errors::ApiError::new(409, e).into();
        }
        Err(crate::server::combos_admin::ComboUpsertError::Invalid(e)) => {
            state.audit("combo.patch", "invalid combo", false);
            return crate::errors::ApiError::new(400, e).into();
        }
        Err(e) => {
            state.audit("combo.patch", format!("id={id} persist failed"), false);
            return crate::errors::ApiError::new(500, e.to_string()).into();
        }
    };
    state.invalidate_models_cache();
    state.audit(
        "combo.patch",
        format!("id={id} name={} enabled={}", saved.name, saved.enabled),
        true,
    );
    let warnings = unknown_combo_target_warnings(&state, &saved);
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({ "ok": true, "combo": saved, "warnings": warnings })),
    )
        .into_response()
}

/// `DELETE /v1/combos/managed/{id}`
pub async fn combos_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let _gate = crate::server::admin::gate_apply_lock();
    if let Some(existing) = state.combos.get(&id) {
        if let Err(e) = combo_write_gate(&state, &headers, Some(&existing), None) {
            return e.into();
        }
    }
    match state.combos.remove(&id) {
        Ok(true) => {
            state.invalidate_models_cache();
            state.audit("combo.remove", format!("id={id}"), true);
            (
                StatusCode::OK,
                axum::Json(serde_json::json!({ "ok": true })),
            )
                .into_response()
        }
        Ok(false) => crate::errors::ApiError::new(404, "combo not found").into(),
        Err(e) => {
            state.audit("combo.remove", format!("id={id} persist failed"), false);
            crate::errors::ApiError::new(500, e).into()
        }
    }
}

/// `GET /v1/combo-presets` — the auto-router catalogue
/// (parity: the Combos page's 自动路由目录).
pub async fn combo_presets(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    // Two honest auto routers (collapsed 2026-12-22): the old
    // fast/vision/coding/opus suffixes never changed the resolver.
    // Legacy ids still resolve via migration in router::combo.
    type TemplateSpec<'a> = (&'a str, &'a str, &'a str, &'a [&'a str], Option<&'a str>);
    let templates_src: [TemplateSpec; 2] = [
        (
            "auto/best",
            "priority",
            "Best",
            &["premium", "balanced"],
            None,
        ),
        (
            "auto/free",
            "priority",
            "Free Only",
            &["free", "coding", "chat"],
            Some("You are a helpful coding assistant. Write clean, efficient code."),
        ),
    ];
    let connected: Vec<String> = state
        .provider_runtime_snapshot()
        .into_iter()
        .filter(|p| p.has_key)
        .map(|p| p.id)
        .collect();
    let templates: Vec<serde_json::Value> = templates_src
        .iter()
        .map(|(id, strategy, title, tags, prompt)| {
            serde_json::json!({
                "id": id,
                "strategy": strategy,
                "title": title,
                "tags": tags,
                "prompt": prompt,
                "available": !connected.is_empty(),
                "resolves_from": connected,
            })
        })
        .collect();
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({
            "templates": templates,
            "total": templates.len(),
        })),
    )
        .into_response()
}

/// `GET /v1/provider-quotas` — quota page data: per-provider severity summary,
/// live window usage and the configured overrides.
pub async fn provider_quotas(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    (StatusCode::OK, axum::Json(provider_quotas_body(&state))).into_response()
}

fn provider_quotas_body(state: &AppState) -> serde_json::Value {
    let overrides = state.quota_overrides.list();
    // Only providers the operator has actually connected. The runtime snapshot
    // enumerates the whole registry, so it also carries every built-in provider
    // — listing those here advertised hundreds of providers nobody had set up,
    // and buried the handful that exist.
    let connections = state.provider_connections.all_unmasked();
    // One snapshot/index set for the whole listing: per connection
    // this used to linear-find the live runtime list and the
    // circuit snapshot, rescan every connection inside
    // models_for_provider (again for every sibling account of the
    // same provider), linear-find the overrides, and recount
    // sibling accounts by rescanning all connections; the
    // key-only and override-only loops then took a second runtime
    // snapshot and rescanned live/providers-with-keys per row.
    // Indexing once (first match wins, as the old finds did)
    // keeps verdicts, counts and row order identical.
    let connected: std::collections::HashSet<&str> =
        connections.iter().map(|c| c.provider.as_str()).collect();
    let by_provider = connections_by_provider(&connections);
    let circuits = state.circuits.snapshot();
    let mut circuit_by_key: HashMap<&str, i64> = HashMap::new();
    for (key, concurrent, _) in &circuits {
        circuit_by_key.entry(key.as_str()).or_insert(*concurrent);
    }
    let runtime = state.provider_runtime_snapshot();
    let mut runtime_by_id: HashMap<&str, &crate::state::ProviderRuntime> = HashMap::new();
    for entry in &runtime {
        runtime_by_id.entry(entry.id.as_str()).or_insert(entry);
    }
    let live_ids: std::collections::HashSet<&str> = runtime
        .iter()
        .map(|p| p.id.as_str())
        .filter(|id| connected.contains(id))
        .collect();
    let mut override_by_provider: HashMap<&str, &crate::server::combos_admin::QuotaOverride> =
        HashMap::new();
    for ov in &overrides {
        override_by_provider
            .entry(ov.provider.as_str())
            .or_insert(ov);
    }
    let providers_with_keys = state.providers_with_keys();
    let with_keys: std::collections::HashSet<&str> =
        providers_with_keys.iter().map(String::as_str).collect();
    let mut known_models_by_provider: HashMap<&str, std::collections::HashSet<String>> =
        HashMap::new();
    let mut accounts: Vec<serde_json::Value> = Vec::new();
    let mut totals = (0u32, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32);
    // One combo-definition index for both account loops below;
    // asking per account rescanned every combo definition per row.
    let combo_usage = combo_usage_index(state);
    for connection in &connections {
        let Some(p) = runtime_by_id.get(connection.provider.as_str()).copied() else {
            continue;
        };
        let circuit_key = format!("{}#{}", connection.provider, connection.id);
        let concurrent = circuit_by_key
            .get(circuit_key.as_str())
            .copied()
            .unwrap_or(0);
        // Learned gates cool one model on this account (scope
        // "account-model"); only the circuit cools the account.
        // cooldownMs is the earliest reset for the stated scope and
        // the reason names that same gate.
        let gate_rows = state.ratelimit.gate_rows_for_account(
            &connection.provider,
            &connection.id,
            crate::router::quota::now_ms(),
        );
        // Blocked = cooldown OR breaker: the snapshot's cooldown
        // column alone read a breaker-open account as available.
        let circuit_cooldown = state.circuits.blocked_remaining_ms(&circuit_key).max(0);
        // Judged once per provider against its grouped slice of
        // the one connection snapshot, then shared by siblings.
        let known_models = known_models_by_provider
            .entry(connection.provider.as_str())
            .or_insert_with(|| {
                let candidates: Vec<_> = by_provider
                    .get(connection.provider.as_str())
                    .map(|group| group.iter().map(|(_, c)| *c).collect())
                    .unwrap_or_default();
                state
                    .models_for_provider_from(&connection.provider, &candidates)
                    .into_iter()
                    .collect()
            });
        // Stale gate rows for delisted ids must not inflate the
        // count: only known models, distinct.
        let gated_known: std::collections::HashSet<&str> = gate_rows
            .iter()
            .map(|row| row.model.as_str())
            .filter(|model| known_models.contains(*model))
            .collect();
        let all_models_gated = !known_models.is_empty() && gated_known.len() >= known_models.len();
        let account_cooling = circuit_cooldown > 0 || all_models_gated;
        let quota_wait = match state.quota.check(
            &connection.provider,
            &connection.id,
            crate::router::quota::now_ms(),
        ) {
            crate::router::quota::Verdict::Exhausted { retry_after_ms, .. } => {
                retry_after_ms as i64
            }
            _ => 0,
        };
        // The account cooldown triple speaks only when the account
        // itself is blocked, and names the longest blocking
        // component behind the wait shown. A single gated model is
        // carried by coolingModels; dressing it as account cooldown
        // made an available account read as cooling everywhere
        // cooldownMs is the badge.
        let gate_wait = if all_models_gated {
            gate_rows
                .iter()
                .filter(|row| known_models.contains(&row.model))
                .min_by_key(|row| row.wait_ms)
        } else {
            None
        };
        let (cooldown, cooldown_reason, cooldown_scope, cooldown_model) = if circuit_cooldown > 0
            && circuit_cooldown >= quota_wait
            && gate_wait.is_none_or(|gate| circuit_cooldown >= gate.wait_ms as i64)
        {
            (
                circuit_cooldown,
                Some("circuit-cooldown".to_string()),
                Some("account".to_string()),
                None,
            )
        } else if quota_wait > 0 && gate_wait.is_none_or(|gate| quota_wait >= gate.wait_ms as i64) {
            (
                quota_wait,
                Some("quota-exhausted".to_string()),
                Some("account".to_string()),
                None,
            )
        } else if let Some(gate) = gate_wait {
            (
                gate.wait_ms as i64,
                Some(gate.reason.to_string()),
                Some(gate.scope.to_string()),
                Some(gate.model.clone()),
            )
        } else {
            (0, None, None, None)
        };
        let oauth = crate::oauth::is_subscription_provider(&connection.provider);
        let has_credential = connection
            .api_key
            .as_ref()
            .is_some_and(|key| !key.is_empty())
            || (oauth
                && (connection
                    .oauth
                    .access_token
                    .as_ref()
                    .is_some_and(|token| !token.is_empty())
                    || connection
                        .oauth
                        .refresh_token
                        .as_ref()
                        .is_some_and(|token| !token.is_empty())))
            || state
                .registry
                .get(&connection.provider)
                .is_some_and(|entry| entry.is_local);
        let ov = override_by_provider.get(p.id.as_str()).copied();
        // Server availability verdict: the same gates admission applies
        // (enabled, credential, circuit cooldown, quota tracker — whose
        // rpm limiter carries the operator cutoff), so the page renders
        // the server's answer instead of deriving colour client-side.
        let (verdict, retry_after_ms) = if !connection.enabled {
            ("disabled", 0)
        } else if !has_credential {
            ("no-credential", 0)
        } else if account_cooling {
            ("cooldown", cooldown as u64)
        } else {
            match state.quota.check(
                &connection.provider,
                &connection.id,
                crate::router::quota::now_ms(),
            ) {
                crate::router::quota::Verdict::Allowed => ("available", 0),
                crate::router::quota::Verdict::Exhausted {
                    retry_after_ms,
                    limit,
                } => {
                    if limit == "rpm" && state.quota.provider_cutoff(&connection.provider).is_some()
                    {
                        ("quota-cutoff", retry_after_ms)
                    } else {
                        ("quota-exhausted", retry_after_ms)
                    }
                }
                crate::router::quota::Verdict::Busy { retry_after_ms } => ("busy", retry_after_ms),
            }
        };
        let available = verdict == "available";
        let active = available;
        // The cutoff is per account (each account gets its own), and
        // admission enforces it in the quota tracker's rpm
        // limiter — so hits/severity must read that same per-account
        // counter, not the provider-wide rate window. Comparing total
        // provider hits to one account's cutoff marked every sibling
        // critical once their combined traffic crossed a single cap.
        let hits = state
            .quota
            .used(
                &connection.provider,
                &connection.id,
                "rpm",
                crate::router::quota::now_ms(),
            )
            .unwrap_or(0);
        let stated = state.ratelimit.stated_remaining_snapshot(
            &connection.provider,
            &connection.id,
            crate::router::quota::now_ms(),
        );
        let severity = match verdict {
            "disabled" => "disabled",
            "available" => {
                crate::server::combos_admin::QuotaStore::severity(hits, ov.and_then(|o| o.cutoff))
            }
            _ => "unavailable",
        };
        match severity {
            "critical" => totals.1 += 1,
            "warning" => totals.2 += 1,
            "healthy" => totals.3 += 1,
            "disabled" => totals.4 += 1,
            "unavailable" => totals.5 += 1,
            _ => totals.6 += 1,
        }
        totals.0 += 1;
        accounts.push(serde_json::json!({
            "provider": p.id,
            "connectionId": connection.id,
            "name": connection.name,
            "enabled": connection.enabled,
            "format": p.format,
            "hasKey": has_credential,
            "active": active,
            "available": available,
            "verdict": verdict,
            "retryAfterMs": retry_after_ms,
            "quotaAvailable": !stated.is_empty(),
            "usageScope": "account",
            "quotaStatus": "Provider quota fetching is not implemented; counters below are this account's local request activity, and the cutoff applies per account",
            "windowHits": hits,
            "statedRemaining": stated.into_iter().map(|(model, dim, fraction, expiry)| serde_json::json!({"model": model, "dimension": dim.name(), "fraction": fraction, "expiresAtMs": expiry})).collect::<Vec<_>>(),
            "concurrent": concurrent,
            "cooldownMs": cooldown,
            "cooldownReason": cooldown_reason,
            "cooldownScope": cooldown_scope,
            "cooldownModel": cooldown_model,
            "coolingModels": gate_rows.iter().map(|row| serde_json::json!({
                "model": row.model, "waitMs": row.wait_ms,
                "reason": row.reason, "scope": row.scope,
            })).collect::<Vec<_>>(),
            "comboUsage": combo_usage(state, &connection.provider, Some(&connection.id)),
            "severity": severity,
            "tier": ov.and_then(|o| o.tier.clone()).unwrap_or_else(|| "unknown".into()),
            "authKind": if oauth { "oauth".to_string() } else {
                ov.and_then(|o| o.auth_kind.clone()).unwrap_or_else(|| "apikey".into())
            },
            "balance": ov.and_then(|o| o.balance),
            "balanceScope": "provider",
            "sharedAccountCount": by_provider.get(connection.provider.as_str()).map_or(0, Vec::len),
            "currency": ov.and_then(|o| o.currency.clone()),
            "cutoff": ov.and_then(|o| o.cutoff),
            "cutoffScope": "account",
            "note": ov.and_then(|o| o.note.clone()),
            "updatedAtMs": ov.map(|o| o.updated_at_ms).unwrap_or(0),
        }));
    }
    for provider in &providers_with_keys {
        if connected.contains(provider.as_str()) {
            continue;
        }
        let runtime = runtime_by_id.get(provider.as_str()).copied();
        let cooldown = runtime.map(|r| r.cooldown_ms).unwrap_or(0);
        let verdict = if cooldown > 0 {
            "cooldown"
        } else {
            "available"
        };
        let severity = if cooldown > 0 {
            "unavailable"
        } else {
            "healthy"
        };
        match severity {
            "healthy" => totals.3 += 1,
            _ => totals.5 += 1,
        }
        totals.0 += 1;
        let stated = state.ratelimit.stated_remaining_snapshot(
            &provider,
            &provider,
            crate::router::quota::now_ms(),
        );
        let ov = override_by_provider.get(provider.as_str()).copied();
        accounts.push(serde_json::json!({
            "provider": provider,
            "connectionId": serde_json::Value::Null,
            "name": provider,
            "enabled": true,
            "format": runtime.map(|r| r.format.clone()).unwrap_or_else(|| "configured".into()),
            "hasKey": true,
            "active": verdict == "available",
            "available": verdict == "available",
            "verdict": verdict,
            "retryAfterMs": cooldown,
            "quotaAvailable": !stated.is_empty(),
            "usageScope": "account",
            "windowHits": state.quota.used(&provider, &provider, "rpm", crate::router::quota::now_ms()).unwrap_or(0),
            "statedRemaining": stated.into_iter().map(|(model, dim, fraction, expiry)| serde_json::json!({"model": model, "dimension": dim.name(), "fraction": fraction, "expiresAtMs": expiry})).collect::<Vec<_>>(),
            "concurrent": runtime.map(|r| r.in_flight).unwrap_or(0),
            "cooldownMs": cooldown,
            "cooldownReason": runtime.and_then(|r| r.cooldown_reason.clone()),
            "cooldownScope": runtime.and_then(|r| r.cooldown_scope.clone()),
            "cooldownModel": runtime.and_then(|r| r.cooldown_model.clone()),
            "coolingModels": [],
            "comboUsage": combo_usage(state, provider, None),
            "severity": severity,
            "tier": ov.and_then(|o| o.tier.clone()).unwrap_or_else(|| "unknown".into()),
            "authKind": ov.and_then(|o| o.auth_kind.clone()).unwrap_or_else(|| "apikey".into()),
            "balance": ov.and_then(|o| o.balance),
            "balanceScope": "provider",
            "sharedAccountCount": 1,
            "currency": ov.and_then(|o| o.currency.clone()),
            "cutoff": ov.and_then(|o| o.cutoff),
            "cutoffScope": "account",
            "note": ov.and_then(|o| o.note.clone()),
            "updatedAtMs": ov.map(|o| o.updated_at_ms).unwrap_or(0),
        }));
    }
    // overrides for providers with no live registration still render an account
    for ov in &overrides {
        if !live_ids.contains(ov.provider.as_str())
            && !connected.contains(ov.provider.as_str())
            && !with_keys.contains(ov.provider.as_str())
        {
            totals.0 += 1;
            totals.6 += 1;
            accounts.push(serde_json::json!({
                "provider": ov.provider,
                "format": "configured",
                "hasKey": true,
                "active": false,
                "available": false,
                "verdict": "not-connected",
                "retryAfterMs": 0,
                "usageScope": "account",
                "windowHits": 0,
                "concurrent": 0,
                "cooldownMs": 0,
                "severity": "unknown",
                "tier": ov.tier.clone().unwrap_or_else(|| "unknown".into()),
                "authKind": ov.auth_kind.clone().unwrap_or_else(|| "apikey".into()),
                "balance": ov.balance,
                "currency": ov.currency.clone(),
                "cutoff": ov.cutoff,
                "cutoffScope": "account",
                "note": ov.note.clone(),
                "updatedAtMs": ov.updated_at_ms,
            }));
        }
    }
    serde_json::json!({
        "accounts": accounts,
        "summary": {
            "total": totals.0, "critical": totals.1,
            "warning": totals.2, "healthy": totals.3,
            "disabled": totals.4, "unavailable": totals.5,
            "unknown": totals.6,
        },
    })
}

/// `POST /v1/provider-quotas/{provider}` — set an account's cutoff/balance/note.
pub async fn provider_quotas_upsert(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(provider): Path<String>,
    bytes: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let body: serde_json::Value = match crate::parse_json_object_body(&bytes) {
        Ok(body) => body,
        Err(e) => return crate::errors::ApiError::new(400, e).into(),
    };
    let _gate = crate::server::admin::gate_apply_lock();
    let before_quota = state
        .quota_overrides
        .list()
        .into_iter()
        .find(|x| x.provider == provider);
    let mut o = before_quota.clone().unwrap_or_default();
    o.provider = provider.clone();
    // Absent = keep, explicit null = clear, value = replace — for every
    // field the drawer sends (it sends null for emptied currency/note,
    // which used to be silently ignored, so they could never clear).
    // Wrong-typed values are a 400, not a silent keep.
    fn patch_num(
        body: &serde_json::Value,
        name: &str,
        slot: &mut Option<f64>,
    ) -> Result<(), String> {
        match body.get(name) {
            None => Ok(()),
            Some(v) if v.is_null() => {
                *slot = None;
                Ok(())
            }
            Some(v) => match v.as_f64().filter(|n| n.is_finite()) {
                Some(n) => {
                    *slot = Some(n);
                    Ok(())
                }
                None => Err(format!("{name} must be a number or null")),
            },
        }
    }
    fn patch_text(
        body: &serde_json::Value,
        name: &str,
        slot: &mut Option<String>,
    ) -> Result<(), String> {
        match body.get(name) {
            None => Ok(()),
            Some(v) if v.is_null() => {
                *slot = None;
                Ok(())
            }
            Some(v) => match v.as_str() {
                Some(t) => {
                    let t = t.trim();
                    *slot = if t.is_empty() {
                        None
                    } else {
                        Some(t.to_string())
                    };
                    Ok(())
                }
                None => Err(format!("{name} must be a string or null")),
            },
        }
    }
    fn patch_count(
        body: &serde_json::Value,
        name: &str,
        slot: &mut Option<u64>,
    ) -> Result<(), String> {
        match body.get(name) {
            None => Ok(()),
            Some(v) if v.is_null() => {
                *slot = None;
                Ok(())
            }
            Some(v) => match v.as_u64() {
                Some(n) => {
                    *slot = Some(n);
                    Ok(())
                }
                None => Err(format!("{name} must be a non-negative integer or null")),
            },
        }
    }
    let patched = (|| -> Result<(), String> {
        patch_num(&body, "cutoff", &mut o.cutoff)?;
        if o.cutoff.is_some_and(|c| !(0.0..=100_000.0).contains(&c)) {
            return Err("cutoff must be between 0 and 100000".to_string());
        }
        if o.cutoff == Some(0.0) {
            o.cutoff = None; // 0 = no threshold, same as empty
        }
        patch_num(&body, "balance", &mut o.balance)?;
        patch_text(&body, "currency", &mut o.currency)?;
        patch_text(&body, "tier", &mut o.tier)?;
        patch_text(&body, "note", &mut o.note)?;
        // auth_kind is read and stored (the drawer has always sent it;
        // it used to be dropped on the floor).
        let mut auth_kind = o.auth_kind.clone();
        patch_text(&body, "auth_kind", &mut auth_kind)?;
        if body.get("authKind").is_some() {
            patch_text(&body, "authKind", &mut auth_kind)?;
        }
        o.auth_kind = match auth_kind.as_deref() {
            None => None,
            Some("apikey") | Some("api_key") | Some("api-key") => Some("apikey".to_string()),
            Some("oauth") => Some("oauth".to_string()),
            Some(other) => {
                return Err(format!(
                    "auth_kind must be \"apikey\" or \"oauth\", got \"{other}\""
                ));
            }
        };
        patch_count(&body, "rpm", &mut o.rpm)?;
        if o.rpm.is_some_and(|v| v > 100_000) {
            return Err("rpm must be at most 100000".to_string());
        }
        patch_count(&body, "concurrent", &mut o.concurrent)?;
        if o.concurrent.is_some_and(|v| v > 10_000) {
            return Err("concurrent must be at most 10000".to_string());
        }
        for (field, value, max) in [
            ("currency", &o.currency, 16usize),
            ("tier", &o.tier, 64),
            ("note", &o.note, 500),
        ] {
            if let Some(value) = value {
                crate::validate_stored_name(field, value, max)?;
            }
        }
        Ok(())
    })();
    if let Err(message) = patched {
        return crate::errors::ApiError::new(400, message).into();
    }
    {
        let mut after = o.clone();
        after.updated_at_ms = before_quota.as_ref().map(|b| b.updated_at_ms).unwrap_or(0);
        let changed = serde_json::to_value(&before_quota).ok() != serde_json::to_value(&after).ok();
        if let Err(e) = crate::server::admin::internal_routing_gate(
            &state,
            &headers,
            changed && crate::server::admin::internal_provider_touched(&state, &provider),
            "changing quota cutoff for an internal provider connection",
        ) {
            return e.into();
        }
    }
    let saved = match state.quota_overrides.try_upsert(o) {
        Ok(saved) => saved,
        Err(e) => {
            state.audit(
                "quota.upsert",
                format!("provider={provider} persist failed"),
                false,
            );
            return crate::errors::ApiError::new(500, e).into();
        }
    };
    // The cutoff gates admission from this moment, not next restart.
    state.sync_quota_cutoffs();
    state.audit("quota.upsert", format!("provider={provider}"), true);
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({ "quota": saved })),
    )
        .into_response()
}

/// Resolve each distinct name once, however often it occurs.
///
/// Combo studio lists config combos then managed ones without
/// deduping, so a name defined in both (or twice in either)
/// occurs per definition and each occurrence repaid a full
/// preview expansion of the identical chain. Preview resolution
/// is pure (no cursor advance, no shuffle — see routing trace),
/// so every occurrence of a name sees the chain the first
/// resolution produced; callers still judge live state per
/// occurrence from that shared chain.
fn resolve_once_per_name<T, F>(
    names: &[String],
    mut resolve: F,
) -> std::collections::HashMap<&str, std::rc::Rc<T>>
where
    F: FnMut(&str) -> T,
{
    let mut resolved: std::collections::HashMap<&str, std::rc::Rc<T>> =
        std::collections::HashMap::new();
    for name in names {
        resolved
            .entry(name.as_str())
            .or_insert_with(|| std::rc::Rc::new(resolve(name)));
    }
    resolved
}

/// `GET /v1/combo-studio` — every combo with its resolved candidate chain and
/// live state (parity: the Combos Studio page's live routing view).
pub async fn combo_studio(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let mut names: Vec<String> = state.config.combos.iter().map(|c| c.name.clone()).collect();
    names.extend(
        state
            .combos
            .list()
            .into_iter()
            .filter(|c| c.enabled)
            .map(|c| c.name),
    );
    let live = state.provider_runtime_snapshot();
    // Index the runtime snapshot by provider id once (first row wins,
    // as the per-candidate linear find returned) and snapshot the
    // keyed-provider set once: per candidate / per combo scans made
    // one studio poll candidates x providers plus a whole-store
    // keyed scan inside every combo's second resolution below.
    let mut live_by_id: std::collections::HashMap<&str, &crate::state::ProviderRuntime> =
        std::collections::HashMap::new();
    for provider in &live {
        live_by_id.entry(provider.id.as_str()).or_insert(provider);
    }
    let connected = crate::server::models::connected_provider_ids(&state);
    // One roster snapshot for every candidate in the poll (see
    // combo health): shared providers judge lanes from the one
    // pool clone; live gates stay fresh per candidate.
    let truth_snapshot = crate::router::combo::CandidateTruthSnapshot::new();
    // One preview expansion per distinct name: duplicate
    // definitions (config + managed, or repeated in either) keep
    // their own row below, judged live per occurrence, but share
    // the identical resolved chain instead of re-expanding it.
    let resolved_by_name = resolve_once_per_name(&names, |name| {
        let _preview = crate::router::combo::PreviewGuard::enter();
        crate::router::combo::resolve_candidates(&state, name)
    });
    let combos: Vec<serde_json::Value> = names
        .iter()
        .map(|name| {
            let candidates = &resolved_by_name[name.as_str()];
            let chain: Vec<serde_json::Value> = candidates
                .iter()
                .map(|c| {
                    let rt = live_by_id.get(c.provider.as_str()).copied();
                    // Candidate truth, not provider truth: a fresh
                    // pinned account is available while a sibling
                    // cools, and a cooling pin is down while the
                    // provider serves. Same verdict as dispatch.
                    let truth =
                        crate::router::combo::candidate_truth_in(&state, c, &truth_snapshot);
                    let skip_reason = truth.skip_reason();
                    serde_json::json!({
                        "provider": c.provider, "model": c.model, "position": c.position,
                        "available": skip_reason.is_none(),
                        "cooldownMs": truth.wait_ms(),
                        "cooldownReason": skip_reason,
                        "coolingAccounts": rt.map(|p| p.cooling_accounts).unwrap_or(0),
                        "accountCount": rt.map(|p| p.account_count).unwrap_or(0),
                        "inFlight": rt.map(|p| p.in_flight).unwrap_or(0),
                        "hasKey": rt.map(|p| p.has_key).unwrap_or(false),
                        "modelBanned": state.circuits.is_model_banned(&c.provider, &c.model),
                        // A model-level cooldown skips this id only; without it
                        // the candidate looks simply absent from the roster.
                        "modelCooldownMs": truth.model_cooldown_ms(),
                        "supportsVision": state.capabilities_for_model(&c.provider, &c.model).supports_vision,
                    })
                })
                .collect();
            let selected = chain.iter().find(|c| {
                c["available"] == serde_json::json!(true)
                    && c["modelBanned"] == serde_json::json!(false)
                    && c["modelCooldownMs"] == serde_json::json!(0)
            });
            serde_json::json!({
                "combo": name,
                "candidates": chain,
                "supportsVision": chain.iter().any(|c| c["supportsVision"] == serde_json::json!(true)),
                "modalities": if chain.iter().any(|c| c["supportsVision"] == serde_json::json!(true)) { serde_json::json!(["text", "image"]) } else { serde_json::json!(["text"]) },
                // From the chain resolved above, not a second fresh
                // expansion of the same combo for one number.
                "contextLength": crate::server::models::combo_context_length_for(&state, candidates.as_slice(), &connected),
                "selected": selected.map(|c| c["provider"].clone()),
                "healthy": selected.is_some(),
            })
        })
        .collect();
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({ "combos": combos })),
    )
        .into_response()
}

/// `GET /v1/routing/trace` — recent requests joined with the routing chain that
/// served (or was resolved for) them (parity: Usage → Route tracing).
pub async fn routing_trace(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let q = Query::from_uri(&uri);
    let limit = q.parse("limit").unwrap_or(50).min(500);
    let live = state.provider_runtime_snapshot();
    let mut live_by_id: std::collections::HashMap<&str, &crate::state::ProviderRuntime> =
        std::collections::HashMap::new();
    for provider in &live {
        live_by_id.entry(provider.id.as_str()).or_insert(provider);
    }
    // Resolve once per distinct model in the page, not once per ring
    // entry: up to 500 entries naming the same combo each paid a
    // fresh expansion (whole managed-store clone, keyed scans) for
    // the identical preview chain. Preview resolution is pure (no
    // cursor advance, no shuffle), so every entry naming one model
    // sees the chain the first resolution produced — one snapshot
    // per model per call; distinct models still resolve fresh.
    let mut resolved_by_model: std::collections::HashMap<
        String,
        std::rc::Rc<Vec<crate::router::combo::Candidate>>,
    > = std::collections::HashMap::new();
    let mut traces = Vec::new();
    for e in state.request_log_snapshot(limit) {
        let candidates = resolved_by_model
            .entry(e.model.clone())
            .or_insert_with(|| {
                let _preview = crate::router::combo::PreviewGuard::enter();
                std::rc::Rc::new(crate::router::combo::resolve_candidates(&state, &e.model))
            })
            .clone();
        let chain: Vec<serde_json::Value> = candidates
            .iter()
            .take(6)
            .map(|c| serde_json::json!({"provider": c.provider, "model": c.model, "position": c.position}))
            .collect();
        traces.push(serde_json::json!({
            "ts_ms": e.ts_ms,
            "model": e.model,
            "provider": e.provider,
            "status": e.status,
            "latency_ms": e.latency_ms,
            "stream": e.stream,
            "compressed": e.compressed,
            "tokens_saved": e.tokens_saved,
            "prompt_tokens": e.prompt_tokens,
            "completion_tokens": e.completion_tokens,
            "fallback": e.status >= 400,
            "candidate_chain": chain,
            "chain_len": chain.len(),
            "served_position": e.provider.as_ref().and_then(|p| {
                candidates.iter().position(|c| &c.provider == p).map(|i| i + 1)
            }),
            "provider_healthy": e.provider.as_deref().and_then(|id| live_by_id.get(id)).map(|p| p.cooldown_ms == 0),
        }));
    }
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({ "traces": traces, "count": traces.len() })),
    )
        .into_response()
}

/// `GET /v1/embedded-services` — local/bundled execution surfaces. The Rust build
/// ships the local provider family (ollama/lmstudio/…); the browser-driven
/// executors of the original are reported as unavailable rather than faked.
pub async fn embedded_services(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let live = state.provider_runtime_snapshot();
    let local: Vec<serde_json::Value> = live
        .iter()
        .filter(|p| {
            p.id.starts_with("ollama") || p.id.starts_with("lmstudio") || p.id.contains("local")
        })
        .map(|p| {
            serde_json::json!({
                "id": p.id, "format": p.format, "hasKey": p.has_key,
                "inFlight": p.in_flight, "cooldownMs": p.cooldown_ms,
                "cooldownReason": p.cooldown_reason, "coolingAccounts": p.cooling_accounts,
                "accountCount": p.account_count,
                "baseUrl": state.base_url_for(&state.registry, &p.id),
                "kind": "local-inference",
            })
        })
        .collect();
    let bundled = [
        ("playwright-scraper", "browser automation for web providers"),
        ("codex-cli", "local Codex CLI bridge"),
        ("claude-code-cli", "local Claude Code bridge"),
        ("gemini-cli", "local Gemini CLI bridge"),
    ];
    let executors: Vec<serde_json::Value> = bundled
        .iter()
        .map(|(id, desc)| {
            serde_json::json!({
                "id": id, "description": desc, "available": false,
                "reason": "browser/CLI executors are not part of the Rust build",
            })
        })
        .collect();
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({
            "localProviders": local,
            "bundledExecutors": executors,
            "pythonRuntime": false,
            "nodeRuntime": false,
        })),
    )
        .into_response()
}

/// `GET /v1/quota-share` — how a provider's quota is shared across keys
/// (parity: the 配额共享 page). The Rust gateway has a single global rate
/// limiter per provider, so the share policy is the provider-level budget.
pub async fn quota_share(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    (StatusCode::OK, axum::Json(quota_share_body(&state))).into_response()
}

fn quota_share_body(state: &AppState) -> serde_json::Value {
    let overrides = state.quota_overrides.list();
    let live = state.provider_runtime_snapshot();
    // First runtime per provider id, indexed once: the per-override
    // linear find this replaces also took the earliest match.
    let mut live_by_provider: HashMap<&str, &crate::state::ProviderRuntime> = HashMap::new();
    for runtime in &live {
        live_by_provider.entry(runtime.id.as_str()).or_insert(runtime);
    }
    let keys = state.api_keys.list();
    let now_ms = crate::server::security::now_ms();
    let enabled_keys = keys.iter().filter(|k| k.is_active_at(now_ms)).count();
    let shares: Vec<serde_json::Value> = overrides
        .iter()
        .map(|o| {
            let rt = live_by_provider.get(o.provider.as_str()).copied();
            let rpm = o.rpm.unwrap_or(crate::router::circuit::DEFAULT_RPM);
            let hits = state.rate.hit_count(&o.provider) as u64;
            serde_json::json!({
                "provider": o.provider,
                "sharedRpm": rpm,
                "windowHits": hits,
                "keysInPool": enabled_keys,
                "perKeyRpm": rpm.checked_div(enabled_keys as u64).unwrap_or(rpm),
                "concurrent": o.concurrent.unwrap_or(6),
                "inFlight": rt.map(|p| p.in_flight).unwrap_or(0),
                "cooldownMs": rt.map(|p| p.cooldown_ms).unwrap_or(0),
                "cooldownReason": rt.and_then(|p| p.cooldown_reason.clone()),
                "tier": o.tier.clone().unwrap_or_else(|| "unknown".into()),
            })
        })
        .collect();
    serde_json::json!({
        "shares": shares,
        "enabledKeys": enabled_keys,
        "totalKeys": keys.len(),
        "note": "the Rust gateway applies one shared budget per provider (rpm + concurrency); per-key split is advisory",
    })
}

/// `GET /v1/cache/health` — cache/dedup effectiveness (parity: Usage → Cache
/// Health). The Rust build has no semantic cache; the numbers reported are the
/// real compression/dedup savings from the request ring.

/// `GET /v1/history?days=N&limit=M` — durable request history from disk.
///
/// `/v1/logs` reads the 500-entry ring buffer: it forgets after 500 requests and
/// loses everything on restart. This queries `history.db` instead (legacy
/// JSONL in fallback), so it survives restarts and covers whole UTC days.
///
/// `days` counts back from today (default 1 = today only, max 365);
/// `limit` caps returned rows, newest first (default 5000). `total` reports how
/// many rows were on disk for the window before the cap was applied.
pub async fn history(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let days: u64 = params
        .get("days")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
        .clamp(1, 365);
    let limit: usize = params
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(5000)
        .clamp(1, 200_000);

    // Same filters as /v1/logs, so a page can ask for one combo or one
    // provider instead of pulling the whole day and narrowing in the
    // browser. Predicates run in SQL; `total` is the pre-cap count.
    let f_provider = params.get("provider").filter(|v| !v.is_empty()).cloned();
    let f_combo = params.get("combo").filter(|v| !v.is_empty()).cloned();
    let f_model = params
        .get("model")
        .map(|v| v.to_lowercase())
        .filter(|v| !v.is_empty());
    let f_errors = params
        .get("errors")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);
    // SQL on a blocking thread: a 500-row page over 400k rows is
    // milliseconds of sync work that must not occupy a tokio worker
    // (home fires this beside chat dispatch).
    let st = state.clone();
    // Serialise the page directly in the blocking compute: routing
    // 500 records through a serde_json::Value tree first doubled
    // the allocation of the largest home response.
    let body = tokio::task::spawn_blocking(move || {
        let (entries, total) = st.history_query(
            days,
            f_provider.as_deref(),
            f_combo.as_deref(),
            f_model.as_deref(),
            f_errors,
            limit,
        );
        #[derive(serde::Serialize)]
        struct HistoryPage<'a> {
            days: u64,
            limit: usize,
            total: usize,
            returned: usize,
            writer: crate::history::HistoryStats,
            entries: &'a [crate::history::HistoryRecord],
        }
        serde_json::to_vec(&HistoryPage {
            days,
            limit,
            total,
            returned: entries.len(),
            writer: st.history_stats(),
            entries: &entries,
        })
        .unwrap_or_else(|_| b"{}".to_vec())
    })
    .await
    .unwrap_or_else(|_| b"{}".to_vec());
    cached_json(bytes::Bytes::from(body))
}

pub async fn cache_health(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    // Durable history, not the in-memory ring: the ring is empty after
    // a restart and never contains TS-imported rows, which made this
    // section read all zeros on a gateway with 283k imported requests.
    // Full-history aggregate, so it joins the single-flight dashboard
    // cache: uncached, 16 concurrent home loads serialised 400k-row
    // scans on the shared connection (perf gate: p50 over 1s, and
    // every other surface queued behind it).
    let body = cached_dashboard_body(
        state,
        "cache-health".to_string(),
        &CACHE_HEALTH_COMPUTE_LOCK,
        |state| {
            let stats = state.compression_cache_stats();
            let saved = stats.tokens_saved;
            let prompt = stats.prompt_tokens.max(0) as u64;
            let by_model: Vec<serde_json::Value> = stats
                .by_model
                .iter()
                .map(|(model, requests, saved)| {
                    serde_json::json!({"model": model, "requests": requests, "tokensSaved": saved})
                })
                .collect();
            serde_json::json!({
                "semanticCache": {"enabled": false, "entries": 0, "hits": 0, "misses": 0,
                                  "reason": "semantic cache is not part of the Rust build"},
                "promptCache": {"readTokens": stats.cache_read_tokens,
                                "writeTokens": stats.cache_write_tokens,
                                "readRequests": stats.cache_read_requests,
                                "promptTokens": stats.prompt_tokens,
                                "reuseRatioPct": if prompt > 0 { ((stats.cache_read_tokens.max(0) as f64 / prompt as f64) * 10000.0).round() / 100.0 } else { 0.0 }},
                "compression": {"requestsCompressed": stats.compressed_requests,
                                "totalRequests": stats.total_requests,
                                "tokensSaved": saved,
                                "byModel": by_model},
                "dedup": {"requestsCompressed": stats.compressed_requests,
                          "tokensSaved": saved,
                          "savedRatioPct": if prompt + saved.max(0) as u64 > 0 { ((saved.max(0) as f64 / (prompt + saved.max(0) as u64) as f64) * 10000.0).round() / 100.0 } else { 0.0 }},
                "sampled": stats.total_requests,
                "source": "durable history (includes imported rows)",
            })
        },
    )
    .await;
    cached_json(body)
}

/// `GET /v1/endpoints` — the Endpoints page: active endpoints, local server
/// identity, the endpoint catalogue with per-endpoint model counts, and the
/// gateway-wide custom system prompt (parity: the original's API 端点 page).
pub async fn endpoints_overview(
    State(state): State<Arc<AppState>>,
    ConnectInfo(remote): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let port = state.config.port;
    let host = state.config.host.clone();
    // Forwarded proto/host are honoured only from a trusted proxy
    // peer (loopback or OMNIROUTE_TRUSTED_PROXIES); otherwise a caller
    // could spoof the public base URL the dashboard hands out. The
    // Host header itself already passed the allowlist guard.
    let trusted_peer =
        crate::server::auth::is_trusted_proxy_peer(remote.ip(), &state.config.trusted_proxies);
    let forwarded_scheme = if trusted_peer {
        headers
            .get("x-forwarded-proto")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(str::trim)
            .filter(|value| *value == "http" || *value == "https")
            .unwrap_or("http")
    } else {
        "http"
    };
    let request_host = headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .filter(|value| {
            !value.trim().is_empty()
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c))
        });
    let public_base = request_host
        .map(|value| format!("{forwarded_scheme}://{value}/v1"))
        .unwrap_or_else(|| format!("{forwarded_scheme}://{}:{}/v1", host, port));
    (
        StatusCode::OK,
        axum::Json(endpoints_overview_body(&state, public_base, port)),
    )
        .into_response()
}

fn endpoints_overview_body(state: &AppState, public_base: String, port: u16) -> serde_json::Value {
    let connected: Vec<String> = state
        .provider_runtime_snapshot()
        .into_iter()
        .filter(|p| p.has_key)
        .map(|p| p.id)
        .collect();
    // One index/snapshot set for the whole listing: per registry
    // id this used to linear-scan `connected`, then judge every
    // connected provider's models twice (once for the total, once
    // for capabilities), each judgment rescanning every
    // connection, and rescan every connection again inside
    // capabilities_for_model for every single model. Models are
    // judged once per connected provider against its grouped
    // slice of the one connection snapshot and capabilities
    // against the snapshot index (connection order and
    // exact-over-wildcard override, as the per-model scan did),
    // so counts and row order are identical. The total still
    // walks the registry ids and the capability rows still walk
    // `connected`, exactly as before.
    let connected_set: std::collections::HashSet<&str> =
        connected.iter().map(String::as_str).collect();
    let connections = state.provider_connections.all_unmasked();
    let by_provider = connections_by_provider(&connections);
    let tag_index = crate::server::capability_tags::CapabilityTagsIndex::new(state, &connections);
    let mut models_by_provider: HashMap<&str, Vec<String>> = HashMap::new();
    for id in &connected {
        models_by_provider.entry(id.as_str()).or_insert_with(|| {
            let candidates: Vec<_> = by_provider
                .get(id.as_str())
                .map(|group| group.iter().map(|(_, c)| *c).collect())
                .unwrap_or_default();
            state.models_for_provider_from(id, &candidates)
        });
    }
    // models exposed by connected providers (the gateway's own catalogue size)
    let models_total: usize = state
        .registry
        .ids()
        .iter()
        .filter(|id| connected_set.contains(id.as_str()))
        .map(|id| models_by_provider.get(id.as_str()).map_or(0, Vec::len))
        .sum();
    // Measured per-endpoint model counts: resolved kind/output of
    // each connected model, never provider counts or one total
    // stamped on every scheme. Unknown kind counts as chat only
    // when no non-text output is stated. One pass over the
    // capability rows; the per-kind/output/input closures this
    // replaces rescanned the whole row set for every scheme.
    let mut caps: Vec<crate::registry::ModelCapabilities> = Vec::new();
    for id in &connected {
        for model in &models_by_provider[id.as_str()] {
            caps.push(tag_index.capabilities_for_model(id, model));
        }
    }
    let (mut embedding, mut music, mut search, mut ocr, mut rerank, mut moderation) =
        (0, 0, 0, 0, 0, 0);
    let (mut image_out, mut audio_out, mut video_out, mut audio_in, mut edit_count) =
        (0, 0, 0, 0, 0);
    let mut chat_models = 0;
    for c in &caps {
        match c.kind.as_deref() {
            Some("chat") => chat_models += 1,
            Some("embedding") => embedding += 1,
            Some("music") => music += 1,
            Some("search") => search += 1,
            Some("ocr") => ocr += 1,
            Some("rerank") => rerank += 1,
            Some("moderation") => moderation += 1,
            Some(_) => {}
            None => {
                if c.output.is_empty() || c.output.iter().any(|o| o == "text") {
                    chat_models += 1;
                }
            }
        }
        // Output counts name a model whose output list states the
        // modality or whose kind is that modality, once either way.
        if c.output.iter().any(|o| o == "image") || c.kind.as_deref() == Some("image") {
            image_out += 1;
        }
        if c.output.iter().any(|o| o == "audio") || c.kind.as_deref() == Some("audio") {
            audio_out += 1;
        }
        if c.output.iter().any(|o| o == "video") || c.kind.as_deref() == Some("video") {
            video_out += 1;
        }
        if c.input.iter().any(|i| i == "audio") {
            audio_in += 1;
        }
        if c.input.iter().any(|i| i == "image") && c.output.iter().any(|o| o == "image") {
            edit_count += 1;
        }
    }
    let schemes = [
        ("chat", "/v1/chat/completions", "chat", chat_models),
        ("responses", "/v1/responses", "chat", chat_models),
        ("completions", "/v1/completions", "chat", chat_models),
        ("messages", "/v1/messages", "chat", chat_models),
        ("embeddings", "/v1/embeddings", "embedding", embedding),
        (
            "images-generations",
            "/v1/images/generations",
            "image",
            image_out,
        ),
        ("images-edits", "/v1/images/edits", "image", edit_count),
        (
            "audio-transcriptions",
            "/v1/audio/transcriptions",
            "audio",
            audio_in,
        ),
        ("audio-speech", "/v1/audio/speech", "audio", audio_out),
        ("music-generations", "/v1/music/generations", "music", music),
        ("videos", "/v1/videos", "video", video_out),
        (
            "videos-generations",
            "/v1/videos/generations",
            "video",
            video_out,
        ),
        ("search", "/v1/search", "search", search),
        // Real routes the catalogue used to omit, forcing the dashboard to
        // patch the list client-side (and hide music/videos/search as
        // "phantom" long after those routes landed).
        (
            "count-tokens",
            "/v1/messages/count_tokens",
            "chat",
            chat_models,
        ),
        ("images-upscale", "/v1/images/upscale", "image", edit_count),
        (
            "audio-translations",
            "/v1/audio/translations",
            "audio",
            audio_in,
        ),
        (
            "speech-to-text",
            "/v1/speech-to-text",
            "audio",
            audio_in,
        ),
        (
            "text-to-speech",
            "/v1/text-to-speech",
            "audio",
            audio_out,
        ),
        ("ocr", "/v1/ocr", "ocr", ocr),
        ("rerank", "/v1/rerank", "rerank", rerank),
        ("moderations", "/v1/moderations", "moderation", moderation),
        ("batches", "/v1/batches", "batch", 0),
        ("files", "/v1/files", "file", 0),
        ("models-list", "/v1/models", "models", models_total),
    ];
    let endpoints: Vec<serde_json::Value> = schemes
        .iter()
        .map(|(id, path, kind, models)| {
            serde_json::json!({"id": id, "path": path, "kind": kind, "models": models})
        })
        .collect();
    let server_id = format!(
        "{:08x}",
        std::process::id() as u64 ^ (crate::server::security::now_ms() as u64)
    );
    serde_json::json!({
        "active": {
            "public": public_base,
            "local": format!("http://localhost:{}/v1", port),
        },
        "localServer": {
            "id": server_id,
            "url": format!("http://localhost:{}/v1", port),
            "running": true,
        },
        "endpoints": endpoints,
        "modelsTotal": models_total,
        "customSystemPrompt": state.custom_system_prompt(),
        "tunnels": [
            {"id": "cloud-router", "label": "Cloud router", "state": "disabled",
             "reason": "the Rust build does not proxy through a cloud control plane"},
            {"id": "cloudflare", "label": "Cloudflare quick tunnel", "state": "not-installed",
             "reason": "tunnel clients are not bundled"},
            {"id": "tailscale", "label": "Tailscale tunnel", "state": "not-installed",
             "reason": "tunnel clients are not bundled"},
            {"id": "ngrok", "label": "ngrok tunnel", "state": "needs-auth",
             "reason": "tunnel clients are not bundled"},
        ],
        "vscodeAlias": {"implemented": false,
                        "reason": "the /api/v1/vscode/<token>/ compatibility alias is not part of the Rust build"},
    })
}

/// `POST /v1/settings/custom-system-prompt` — set (or clear) the gateway-wide
/// system prompt injected into every chat request.
pub async fn custom_system_prompt_set(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let body: serde_json::Value = match crate::parse_json_object_body(&bytes) {
        Ok(body) => body,
        Err(e) => return crate::errors::ApiError::new(400, e).into(),
    };
    let value = body
        .get("prompt")
        .and_then(|p| p.as_str())
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string);
    // Gateway-wide injection into every request: operator/master
    // to set or clear; unchanged round-trip stays admin-ok. The
    // compare and the set are one checked write under the prompt
    // lock, so a stale admin no-op cannot undo an operator edit.
    let admin_credential = crate::server::auth::is_admin_key_credential(&state, &headers);
    match state.set_custom_system_prompt_checked(value.clone(), admin_credential) {
        Ok(()) => {}
        Err(None) => {
            return crate::errors::ApiError::new(
                403,
                "changing the gateway-wide custom system prompt requires an operator session or the master key",
            )
            .into();
        }
        Err(Some(e)) => {
            state.audit("settings.custom_system_prompt", "persist failed", false);
            return crate::errors::ApiError::new(500, e).into();
        }
    }
    state.audit(
        "settings.custom_system_prompt",
        if value.is_some() { "set" } else { "cleared" },
        true,
    );
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({ "customSystemPrompt": value })),
    )
        .into_response()
}

#[cfg(test)]
mod observability_tests {
    use super::{Query, audit_page, latency_summary, logs_page, percentile_ms, route_latency};
    use crate::state::{AuditEntry, RequestLogEntry};

    fn row(ts: u128, provider: &str, status: u16, latency: u64) -> RequestLogEntry {
        RequestLogEntry {
            id: String::new(),
            ts_ms: ts,
            model: format!("{provider}/m{ts}"),
            combo: if ts.is_multiple_of(2) {
                Some("even".into())
            } else {
                None
            },
            combo_known: true,
            routed_model: Some(format!("{provider}/m{ts}")),
            provider: Some(provider.into()),
            account: Some(format!("acct-{provider}")),
            requester: Some("key-a".into()),
            api_key_id: None,
            endpoint: "/v1/chat/completions".into(),
            reasoning_effort: None,
            client_ip: None,
            status,
            latency_ms: latency,
            tokens_saved: 0,
            compressed: false,
            prompt_tokens: 1,
            completion_tokens: 1,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            neurons: 0.0,
            stream: ts % 3 == 0,
            selection_reason: None,
            is_fallback: None,
            request_id: String::new(),
        }
    }

    fn query(path: &str) -> Query {
        Query::from_uri(&path.parse().unwrap())
    }

    #[test]
    fn logs_page_reports_total_facets_and_pages_without_overlap() {
        // Newest first, as the snapshot delivers them.
        let rows: Vec<_> = (0..10u128)
            .rev()
            .map(|i| {
                row(
                    i,
                    if i % 2 == 0 { "alpha" } else { "beta" },
                    if i == 9 { 500 } else { 200 },
                    i as u64 * 10,
                )
            })
            .collect();
        let q = query("/v1/logs?provider=alpha,beta&limit=4");
        let (page1, total, facets) = logs_page(&rows, &q, 0, 4);
        assert_eq!(total, 10);
        assert_eq!(
            page1.iter().map(|e| e.ts_ms).collect::<Vec<_>>(),
            vec![9, 8, 7, 6]
        );
        let (page3, _, _) = logs_page(&rows, &q, 8, 4);
        assert_eq!(
            page3.iter().map(|e| e.ts_ms).collect::<Vec<_>>(),
            vec![1, 0]
        );
        // Past-the-end offset: empty page, true total (no wrap, no error).
        let (past, total, _) = logs_page(&rows, &q, 50, 4);
        assert!(past.is_empty() && total == 10);
        // Facets cover the matched set, not the page, and sum to total.
        let providers = facets["provider"]["values"].as_array().unwrap();
        assert_eq!(
            providers
                .iter()
                .map(|v| v["count"].as_u64().unwrap())
                .sum::<u64>(),
            10
        );
        assert_eq!(facets["provider"]["distinct"], 2);
        assert_eq!(
            facets["status_class"]["values"][0],
            serde_json::json!({"value": "2xx", "count": 9})
        );
        assert_eq!(
            facets["combo"]["distinct"], 2,
            "(none) bucket keeps plain rows counted"
        );
    }

    #[test]
    fn log_facets_exclude_their_own_dimension() {
        // alpha: 3 ok; beta: 2 ok + 1 error.
        let rows = vec![
            row(1, "alpha", 200, 10),
            row(2, "alpha", 200, 10),
            row(3, "alpha", 200, 10),
            row(4, "beta", 200, 10),
            row(5, "beta", 200, 10),
            row(6, "beta", 500, 10),
        ];
        let (_, total, facets) = logs_page(&rows, &query("/v1/logs?provider=alpha"), 0, 10);
        assert_eq!(total, 3);
        // Provider facet ignores the provider filter: beta still
        // counted, so the UI can offer switching to it.
        let providers = facets["provider"]["values"].as_array().unwrap();
        assert_eq!(providers.len(), 2, "{providers:?}");
        assert!(
            providers
                .iter()
                .any(|v| v["value"] == "beta" && v["count"] == 3)
        );
        // Other dimensions respect the provider filter.
        assert_eq!(
            facets["status_class"]["values"],
            serde_json::json!([{"value": "2xx", "count": 3}])
        );
        // And status_class excludes its own filter in return.
        let (_, total, facets) = logs_page(&rows, &query("/v1/logs?errors=1"), 0, 10);
        assert_eq!(total, 1);
        let classes = facets["status_class"]["values"].as_array().unwrap();
        assert!(
            classes
                .iter()
                .any(|v| v["value"] == "2xx" && v["count"] == 5),
            "{classes:?}"
        );
        assert!(
            classes
                .iter()
                .any(|v| v["value"] == "5xx" && v["count"] == 1)
        );
        // Provider facet respects errors=1.
        assert_eq!(
            facets["provider"]["values"],
            serde_json::json!([{"value": "beta", "count": 1}])
        );
    }

    #[test]
    fn logs_query_searches_text_and_bounds_time_and_latency() {
        let rows = vec![
            row(100, "alpha", 200, 50),
            row(200, "beta", 429, 900),
            row(300, "alpha", 200, 5),
        ];
        let (_, total, _) = logs_page(&rows, &query("/v1/logs?q=BETA"), 0, 10);
        assert_eq!(total, 1, "q matches provider case-insensitively");
        let (_, total, _) = logs_page(&rows, &query("/v1/logs?q=429"), 0, 10);
        assert_eq!(total, 1, "q matches the status code");
        let (_, total, _) = logs_page(&rows, &query("/v1/logs?since_ms=150&until_ms=250"), 0, 10);
        assert_eq!(total, 1);
        let (_, total, _) = logs_page(&rows, &query("/v1/logs?min_latency_ms=100&class=4"), 0, 10);
        assert_eq!(total, 1);
        let (_, total, _) = logs_page(
            &rows,
            &query("/v1/logs?account=acct-alpha&endpoint=/v1/chat/completions"),
            0,
            10,
        );
        assert_eq!(total, 2);
        let (_, total, _) = logs_page(&rows, &query("/v1/logs?status=200,429"), 0, 10);
        assert_eq!(total, 3, "comma facet is OR within the facet");
    }

    #[test]
    fn merged_logs_show_imported_history_with_empty_then_live_ring() {
        let dir = tempfile::tempdir().unwrap();
        let now = crate::server::security::now_ms();
        // Imported usage (source_key set, retention-exempt) with no live
        // traffic yet: the Pedro case — ring 0/500, Logs must not be empty.
        let imported: Vec<_> = (0..3u128)
            .map(|i| {
                let mut record = crate::history::HistoryRecord::from_entry(
                    &row(now - 10_000 + i * 1000, "alpha", 200, 10),
                    i as u64,
                    7,
                );
                record.source_key = Some(format!("ts-import:test-{i}"));
                record
            })
            .collect();
        crate::history::import_history_rows(dir.path(), &imported, false).unwrap();
        let mut state =
            crate::state::AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        state.history = crate::history::HistoryWriter::start(dir.path().to_path_buf(), 30);

        let merged = super::merged_logs(&state, &query("/v1/logs"), 100, None);
        assert_eq!(merged.total, 3, "imported rows visible with empty ring");
        assert_eq!(merged.durable_total, 3);
        assert_eq!(merged.rows.len(), 3);
        assert_eq!(merged.rows[0].ts_ms, now - 8_000, "newest first");

        // Live traffic flushes to history too: the boundary row exists in
        // both sources and must count once; facets sum to the total.
        state.log_request(row(now - 1_000, "beta", 500, 20));
        state.log_request(row(now, "beta", 200, 20));
        state.history.flush();
        let merged = super::merged_logs(&state, &query("/v1/logs"), 100, None);
        assert_eq!(merged.total, 5, "ring twins not double-counted");
        assert_eq!(merged.ring_matched, 2);
        assert_eq!(merged.durable_total, 3);
        let providers = merged.facets["provider"]["values"].as_array().unwrap();
        assert_eq!(
            providers
                .iter()
                .map(|v| v["count"].as_u64().unwrap())
                .sum::<u64>(),
            5,
            "facets cover ring + durable"
        );
        // Filters apply to the durable half in SQL.
        let merged = super::merged_logs(
            &state,
            &query("/v1/logs?provider=alpha&errors=1"),
            100,
            None,
        );
        assert_eq!(merged.total, 0);
        let merged = super::merged_logs(&state, &query("/v1/logs?q=alpha"), 2, None);
        assert_eq!(merged.total, 3);
        assert_eq!(merged.rows.len(), 2, "fetch bound caps candidates");
        // Stable row ids: present, unique, and the ring rows keep the
        // id their durable twins carry (no double identity).
        let merged = super::merged_logs(&state, &query("/v1/logs"), 100, None);
        let mut ids: Vec<&str> = merged.rows.iter().map(|r| r.id.as_str()).collect();
        assert!(ids.iter().all(|id| !id.is_empty()), "{ids:?}");
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(
            ids.len(),
            merged.rows.len(),
            "ids unique across ring+durable"
        );
        assert!(
            merged.rows.iter().any(|r| r.id.starts_with("ts-import:")),
            "imported rows keep their source-key id"
        );
        // Exclude-own-dimension across the merge: provider=alpha
        // still counts beta (ring + boundary twin once, not twice).
        let merged = super::merged_logs(&state, &query("/v1/logs?provider=alpha"), 100, None);
        assert_eq!(merged.total, 3);
        let providers = merged.facets["provider"]["values"].as_array().unwrap();
        let count = |name: &str| {
            providers
                .iter()
                .find(|v| v["value"] == name)
                .map(|v| v["count"].as_u64().unwrap())
        };
        assert_eq!(count("alpha"), Some(3));
        assert_eq!(
            count("beta"),
            Some(2),
            "beta counted once per row: {providers:?}"
        );
        // New dimensions ride the same merge.
        for dim in ["model", "account", "api_key"] {
            assert!(
                merged.facets[dim]["distinct"].as_u64().unwrap() >= 1,
                "{dim} facet present"
            );
        }
        // Cursor page across ring+durable: strictly after the
        // second-newest row, whole-set total unchanged.
        let merged = super::merged_logs(&state, &query("/v1/logs"), 100, None);
        let second = &merged.rows[1];
        let cursor = crate::history::LogCursor {
            ts_ms: second.ts_ms,
            id: second.id.clone(),
        };
        let merged = super::merged_logs(&state, &query("/v1/logs"), 100, Some(&cursor));
        assert_eq!(merged.total, 5, "cursor does not shrink the total");
        assert_eq!(merged.rows.len(), 3, "rows after the cursor only");
        assert!(merged.rows.iter().all(|r| cursor.is_after(r.ts_ms, &r.id)));
        // Facet value search scoped to one dimension.
        let merged = super::merged_logs(
            &state,
            &query("/v1/logs?facet_q=alpha&facet_dim=provider"),
            100,
            None,
        );
        assert_eq!(merged.facets["provider"]["distinct"], 2);
        assert_eq!(merged.facets["provider"]["matched"], 1);
        assert_eq!(
            merged.facets["provider"]["values"],
            serde_json::json!([{"value": "alpha", "count": 3}])
        );
        assert_eq!(
            merged.facets["combo"]["matched"], merged.facets["combo"]["distinct"],
            "facet_dim scopes the search"
        );
    }

    #[test]
    fn facet_search_finds_values_past_the_top_50_cap() {
        let rows: Vec<_> = (0..60u128)
            .map(|i| row(i, &format!("p{i:02}"), 200, 10))
            .collect();
        let (_, _, facets) = logs_page(&rows, &query("/v1/logs"), 0, 10);
        assert_eq!(facets["provider"]["values"].as_array().unwrap().len(), 50);
        assert_eq!(facets["provider"]["distinct"], 60);
        // p59 ranks past the cap; facet_q filters before capping.
        let (_, _, facets) = logs_page(
            &rows,
            &query("/v1/logs?facet_q=p59&facet_dim=provider"),
            0,
            10,
        );
        assert_eq!(
            facets["provider"]["values"],
            serde_json::json!([{"value": "p59", "count": 1}])
        );
        assert_eq!(facets["provider"]["matched"], 1);
        // facet_limit raises the cap itself (bounded at 500).
        let (_, _, facets) = logs_page(&rows, &query("/v1/logs?facet_limit=60"), 0, 10);
        assert_eq!(facets["provider"]["values"].as_array().unwrap().len(), 60);
        // Model/account/api-key dimensions + their exact filters.
        let (_, total, _) = logs_page(
            &rows,
            &query("/v1/logs?model_exact=p07/m7&api_key=key-a&account=acct-p07"),
            0,
            10,
        );
        assert_eq!(total, 1);
        let (_, total, facets) = logs_page(&rows, &query("/v1/logs?account=acct-p07"), 0, 10);
        assert_eq!(total, 1);
        assert_eq!(
            facets["account"]["distinct"], 60,
            "account facet excludes its own filter"
        );
        assert_eq!(
            facets["model"]["values"],
            serde_json::json!([{"value": "p07/m7", "count": 1}])
        );
        assert_eq!(
            facets["api_key"]["values"],
            serde_json::json!([{"value": "key-a", "count": 1}])
        );
    }

    #[test]
    fn route_latency_groups_by_endpoint_with_percentiles() {
        let mut rows: Vec<_> = (1..=100u128)
            .map(|i| row(i, "alpha", if i > 90 { 500 } else { 200 }, i as u64))
            .collect();
        let mut legacy = row(0, "alpha", 200, 7);
        legacy.endpoint = String::new();
        rows.push(legacy);
        let routes = route_latency(&rows);
        assert_eq!(routes.len(), 2);
        let chat = &routes[0];
        assert_eq!(chat["route"], "/v1/chat/completions");
        assert_eq!(chat["requests"], 100);
        assert_eq!(chat["errors"], 10);
        assert_eq!(chat["error_rate"], 10.0);
        assert_eq!(chat["p50_latency_ms"], 50);
        assert_eq!(chat["p95_latency_ms"], 95);
        assert_eq!(chat["p99_latency_ms"], 99);
        assert_eq!(chat["max_latency_ms"], 100);
        assert_eq!(
            routes[1]["route"], "(unknown)",
            "pre-endpoint rows stay visible"
        );
        // Resource-id endpoints collapse to one templated route, however
        // many distinct ids the sample carries.
        let mut resource_rows: Vec<_> = (0..50u128)
            .map(|i| {
                let mut r = row(i, "alpha", 200, 5);
                r.endpoint = format!("/v1/files/file-{i}/content");
                r
            })
            .collect();
        let mut batch = row(99, "alpha", 200, 5);
        batch.endpoint = "/v1/batches/batch-xyz/cancel".into();
        resource_rows.push(batch);
        let routes = route_latency(&resource_rows);
        assert_eq!(routes.len(), 2, "ids must not mint routes: {routes:?}");
        assert_eq!(routes[0]["route"], "/v1/files/{id}/content");
        assert_eq!(routes[0]["requests"], 50);
        assert_eq!(routes[1]["route"], "/v1/batches/{id}/cancel");
        assert_eq!(
            crate::state::route_label("uploads/up-1/parts"),
            "uploads/{id}/parts"
        );
        assert_eq!(
            crate::state::route_label("/v1/videos/generations"),
            "/v1/videos/generations"
        );
        assert_eq!(
            crate::state::route_label("/v1/videos/vid-1"),
            "/v1/videos/{id}"
        );
        assert_eq!(
            crate::state::route_label("/v1/chat/completions"),
            "/v1/chat/completions"
        );
        assert_eq!(crate::state::route_label("/v1/files"), "/v1/files");
        assert_eq!(
            crate::state::model_label("openai/files/file-1/content"),
            "openai/files/{id}/content"
        );
        assert_eq!(
            crate::state::model_label("openai/videos/generations"),
            "openai/videos/generations"
        );
        assert_eq!(crate::state::model_label("openai/gpt-5"), "openai/gpt-5");
        assert_eq!(
            crate::state::model_label("openrouter/meta-llama/llama-3"),
            "openrouter/meta-llama/llama-3"
        );
        assert_eq!(percentile_ms(&[], 95), 0);
        assert_eq!(latency_summary(vec![])["sampled"], 0);
        assert_eq!(latency_summary(vec![10, 20, 30])["avg_ms"], 20);
    }

    #[test]
    fn audit_page_filters_and_pages_the_whole_ring() {
        let rows: Vec<_> = (0..6u128)
            .map(|i| AuditEntry {
                ts_ms: i,
                action: if i % 2 == 0 {
                    "key.create".into()
                } else {
                    "combo.upsert".into()
                },
                detail: format!("thing {i}"),
                ok: i != 5,
                actor: String::new(),
                ip: String::new(),
                request_id: String::new(),
            })
            .collect();
        let (page, total) = audit_page(
            &rows,
            &query("/v1/audit?action=key.create,combo.upsert&ok=false"),
            0,
            10,
        );
        assert_eq!(total, 1);
        assert_eq!(page[0].ts_ms, 5);
        let (page, total) = audit_page(&rows, &query("/v1/audit?q=THING%203"), 0, 10);
        assert_eq!((total, page[0].ts_ms), (1, 3));
        let (page, total) = audit_page(&rows, &query("/v1/audit"), 4, 10);
        assert_eq!((total, page.len()), (6, 2));
        // Facets exclude their own dimension: filtering to one action
        // still counts the other; ok facet respects the action filter.
        let facets = super::audit_facets_ring(&rows, &query("/v1/audit?action=key.create"));
        let mut action = facets.action.clone();
        action.sort();
        assert_eq!(
            action,
            vec![
                ("combo.upsert".to_string(), 3),
                ("key.create".to_string(), 3)
            ]
        );
        assert_eq!(facets.ok, vec![("true".to_string(), 3)]);
    }
}

#[cfg(test)]
mod combo_log_filter_tests {
    use crate::state::RequestLogEntry;

    fn row(id: usize, combo: Option<&str>) -> RequestLogEntry {
        RequestLogEntry {
            id: String::new(),
            ts_ms: id as u128,
            model: combo.unwrap_or("m").to_string(),
            combo: combo.map(str::to_string),
            combo_known: true,
            routed_model: Some("p/m".into()),
            provider: Some("p".into()),
            account: None,
            requester: None,
            api_key_id: None,
            endpoint: "/v1/chat/completions".into(),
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
            request_id: String::new(),
        }
    }

    /// The combo filter must run over the whole ring, not over a gateway-wide
    /// "newest N" slice: a low-traffic combo otherwise shows an empty list while
    /// its KPIs report requests.
    #[test]
    fn filtering_by_combo_survives_a_flood_of_unrelated_traffic() {
        let mut rows: Vec<RequestLogEntry> = Vec::new();
        rows.push(row(1, Some("rare-combo")));
        for i in 2..200 {
            rows.push(row(i, Some("noisy-combo")));
        }
        rows.push(row(200, Some("rare-combo")));

        let path = "/v1/logs?limit=200&combo=rare-combo";
        let q = super::Query::from_uri(&path.parse().unwrap());
        let out = super::filter_logs(&rows, &q, 200);
        assert_eq!(out.len(), 2, "both rare-combo rows must survive the filter");
        assert!(out.iter().all(|e| e.combo.as_deref() == Some("rare-combo")));

        // Without the filter the same query returns the newest rows only.
        let unfiltered = super::Query::from_uri(&"/v1/logs?limit=5".parse().unwrap());
        assert_eq!(super::filter_logs(&rows, &unfiltered, 5).len(), 5);
    }

    /// A plain provider/model request has no combo and must not be credited to
    /// one — the filter is exact, not a prefix/model match.
    #[test]
    fn a_combo_filter_excludes_plain_traffic() {
        let rows = vec![row(1, None), row(2, Some("named"))];
        let q = super::Query::from_uri(&"/v1/logs?combo=named".parse().unwrap());
        let out = super::filter_logs(&rows, &q, 100);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].combo.as_deref(), Some("named"));
    }
}

#[cfg(test)]
mod combo_attribution_tests {
    use super::{combo_hit, legacy_entries_by_combo, resolve_once_per_name};
    use crate::state::RequestLogEntry;

    fn entry(model: &str, combo: Option<&str>, combo_known: bool) -> RequestLogEntry {
        RequestLogEntry {
            id: String::new(),
            ts_ms: 0,
            model: model.to_string(),
            combo: combo.map(str::to_string),
            combo_known,
            routed_model: None,
            provider: None,
            account: None,
            requester: None,
            api_key_id: None,
            endpoint: String::new(),
            reasoning_effort: None,
            client_ip: None,
            status: 200,
            latency_ms: 1,
            tokens_saved: 0,
            compressed: false,
            prompt_tokens: 0,
            completion_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            neurons: 0.0,
            stream: false,
            selection_reason: None,
            is_fallback: None,
            request_id: String::new(),
        }
    }

    /// D1: a plain request must not be credited to a combo just because that
    /// combo names the model. With the field asserted as "no combo", the
    /// loose model match must not run — or a zero-traffic combo reports 100%
    /// success off someone else's request.
    #[test]
    fn a_plain_request_is_not_attributed_to_a_combo() {
        let e = entry("prov/model", None, true);
        assert!(
            !combo_hit(&e, "some-combo", &["prov".into()], &["model".into()]),
            "plain traffic was credited to a combo"
        );
        // ...and still is not credited when the combo matches only by model
        assert!(!combo_hit(
            &e,
            "other",
            &["prov".into()],
            &["prov/model".into()]
        ));
    }

    /// A combo request matches only its own combo, never a sibling.
    #[test]
    fn a_combo_request_matches_only_its_own_combo() {
        let e = entry("coding-flash", Some("coding-flash"), true);
        assert!(combo_hit(&e, "coding-flash", &[], &[]));
        assert!(
            !combo_hit(&e, "coding-plan", &[], &["coding-flash".into()]),
            "a combo request leaked into a sibling combo"
        );
    }

    /// Rows from before the field existed keep the old model-based answer —
    /// including the provider-prefix form (`prov/model` matching a `prov` step).
    #[test]
    fn legacy_rows_fall_back_to_model_matching() {
        let bare = entry("model", None, false);
        assert!(
            combo_hit(&bare, "old-combo", &[], &["model".into()]),
            "bare name missed"
        );

        let qualified = entry("prov/model", None, false);
        assert!(
            combo_hit(&qualified, "old-combo", &["prov".into()], &[]),
            "provider-prefixed form missed"
        );
        // and a name/declared-model exact match
        assert!(combo_hit(&qualified, "prov/model", &[], &[]));

        assert!(
            !combo_hit(&bare, "unrelated", &[], &[]),
            "spurious legacy hit"
        );
        assert!(
            !combo_hit(&qualified, "unrelated", &[], &["other".into()]),
            "spurious legacy hit"
        );
    }

    /// The once-per-call legacy index must credit exactly the rows
    /// the old per-combo `combo_hit` scan did, in the same ring
    /// order, once per combo — across overlapping combos, repeated
    /// providers/models, slash-bearing and empty providers, and
    /// exact name/model/provider matches. Known rows are carried
    /// by the cumulative counters and never grouped.
    #[test]
    fn legacy_index_matches_per_combo_scan() {
        // (name, providers, models)
        let definitions: Vec<(String, Vec<String>, Vec<String>)> = vec![
            (
                "alpha".into(),
                vec!["prov".into(), "prov".into(), "a/b".into()],
                vec!["model".into(), "model".into()],
            ),
            ("beta".into(), vec!["prov".into()], vec!["alpha".into()]),
            ("gamma".into(), vec![String::new()], vec![]),
            ("prov/model".into(), vec![], vec![]),
            ("delta".into(), vec!["a".into()], vec!["prov".into()]),
        ];
        let combos: Vec<(&str, &[String], &[String])> = definitions
            .iter()
            .map(|(name, providers, models)| {
                (name.as_str(), providers.as_slice(), models.as_slice())
            })
            .collect();
        let models = [
            "prov/model", // provider prefix, name, and declared-provider exacts
            "model",      // declared model
            "alpha",      // combo name + another combo's declared model
            "a/b/c",      // slash-bearing provider prefix + plain provider prefix
            "a/x",        // plain provider prefix only
            "prov",       // exact provider + declared model
            "/x",         // empty provider prefix
            "",           // exact empty provider
            "unrelated",
            "provx/model", // provider name is not a slash-prefix
        ];
        let mut rows: Vec<RequestLogEntry> = models
            .iter()
            .enumerate()
            .map(|(i, model)| {
                let mut e = entry(model, None, false);
                e.ts_ms = i as u128;
                e
            })
            .collect();
        // A known row naming a combo must not be grouped as legacy.
        let mut known = entry("prov/model", Some("alpha"), true);
        known.ts_ms = 99;
        rows.push(known);
        let legacy: Vec<&RequestLogEntry> = rows.iter().collect();

        let grouped = legacy_entries_by_combo(&legacy, &combos);
        assert_eq!(grouped.len(), combos.len());
        for (idx, (name, providers, declared)) in definitions.iter().enumerate() {
            let expected: Vec<u128> = rows
                .iter()
                .filter(|e| !e.combo_known && combo_hit(e, name, providers, declared))
                .map(|e| e.ts_ms)
                .collect();
            let actual: Vec<u128> = grouped[idx].iter().map(|e| e.ts_ms).collect();
            assert_eq!(actual, expected, "combo {name}");
        }
    }

    /// Duplicate combo names in studio resolve once per distinct
    /// name; every occurrence still maps to that one chain.
    #[test]
    fn duplicate_names_resolve_once() {
        let names: Vec<String> = ["alpha", "beta", "alpha", "alpha", "gamma", "beta"]
            .iter()
            .map(|name| name.to_string())
            .collect();
        let calls = std::cell::Cell::new(0usize);
        let resolved = resolve_once_per_name(&names, |name| {
            calls.set(calls.get() + 1);
            format!("chain-{name}")
        });
        assert_eq!(calls.get(), 3, "one resolution per distinct name");
        assert_eq!(resolved.len(), 3);
        for name in &names {
            assert_eq!(resolved[name.as_str()].as_str(), format!("chain-{name}"));
        }
        assert!(resolve_once_per_name(&[], |name: &str| name.to_string()).is_empty());
    }
}

#[cfg(test)]
mod asset_response_tests {
    use super::*;

    #[test]
    fn dashboard_aggregate_cache_is_entry_and_byte_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // Generation-keyed bodies: far more distinct keys than the cap,
        // each catalog-sized. Oldest generations must evict, newest stays.
        for generation in 0..64 {
            dashboard_cache_put(
                &state,
                format!("provider-catalog:{generation}:0"),
                bytes::Bytes::from(vec![b'x'; 256 * 1024]),
            );
        }
        let cache = state.dashboard_cache.lock().unwrap();
        assert!(
            cache.len() <= DASHBOARD_CACHE_MAX_ENTRIES,
            "entries {}",
            cache.len()
        );
        assert!(
            cache.values().map(|(_, body)| body.len()).sum::<usize>() <= DASHBOARD_CACHE_MAX_BYTES
        );
        assert!(
            cache.contains_key("provider-catalog:63:0"),
            "newest retained"
        );
        assert!(
            !cache.contains_key("provider-catalog:0:0"),
            "oldest evicted"
        );
    }

    #[test]
    fn b2g5_dashboard_eviction_cannot_flush_models_cache() {
        // Regression: models bodies shared dashboard_cache, whose
        // 4 MiB aggregate budget evicted the 14 MB models entry on any
        // analytics put, forcing a full rebuild per picker poll.
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        state.models_cache.lock().unwrap().insert(
            "models:all".to_string(),
            std::sync::Arc::new(crate::server::models::ModelsCacheEntry::new(
                bytes::Bytes::from(vec![b'x'; 14 * 1024 * 1024]),
                std::collections::HashMap::new(),
            )),
        );
        for generation in 0..64 {
            dashboard_cache_put(
                &state,
                format!("usage-analytics:{generation}"),
                bytes::Bytes::from(vec![b'y'; 256 * 1024]),
            );
        }
        assert!(
            state
                .models_cache
                .lock()
                .unwrap()
                .contains_key("models:all"),
            "aggregate eviction must not touch the models cache"
        );
        // And invalidation clears models only, not aggregates.
        state.invalidate_models_cache();
        assert!(state.models_cache.lock().unwrap().is_empty());
        assert!(!state.dashboard_cache.lock().unwrap().is_empty());
    }

    #[test]
    fn asset_response_gzips_and_revalidates() {
        use std::io::Read as _;
        let body: &'static [u8] = APP_JS.as_bytes();
        // Plain request: raw body, strong ETag present.
        let plain = asset_response(
            &HeaderMap::new(),
            "application/javascript",
            body,
            "no-cache",
        );
        assert_eq!(plain.status(), StatusCode::OK);
        let etag = plain.headers()[header::ETAG].to_str().unwrap().to_string();
        assert!(plain.headers().get(header::CONTENT_ENCODING).is_none());

        // Gzip request: encoded body that round-trips to the asset.
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, "gzip".parse().unwrap());
        let gzipped = asset_response(&headers, "application/javascript", body, "no-cache");
        assert_eq!(gzipped.headers()[header::CONTENT_ENCODING], "gzip");
        // Different representation, different strong ETag.
        let gzip_etag = gzipped.headers()[header::ETAG]
            .to_str()
            .unwrap()
            .to_string();
        assert_ne!(gzip_etag, etag);
        assert!(gzip_etag.contains("-gzip"));
        let encoded =
            futures::executor::block_on(axum::body::to_bytes(gzipped.into_body(), usize::MAX))
                .unwrap();
        assert!(encoded.len() < body.len() / 2, "app.js should gzip well");
        let mut decoded = Vec::new();
        flate2::read::GzDecoder::new(&encoded[..])
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded, body);

        // Revalidation with the gzip ETag: bodyless 304.
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, "gzip".parse().unwrap());
        headers.insert(header::IF_NONE_MATCH, gzip_etag.parse().unwrap());
        let revalidated = asset_response(&headers, "application/javascript", body, "no-cache");
        assert_eq!(revalidated.status(), StatusCode::NOT_MODIFIED);

        // The identity ETag must not 304 a gzip request (wrong bytes).
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, "gzip".parse().unwrap());
        headers.insert(header::IF_NONE_MATCH, etag.parse().unwrap());
        let cross = asset_response(&headers, "application/javascript", body, "no-cache");
        assert_eq!(cross.status(), StatusCode::OK);

        // Coding tokens are case-insensitive.
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, "GZIP".parse().unwrap());
        let upper = asset_response(&headers, "application/javascript", body, "no-cache");
        assert_eq!(upper.headers()[header::CONTENT_ENCODING], "gzip");

        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, "br".parse().unwrap());
        let brotlied = asset_response(&headers, "application/javascript", body, "no-cache");
        assert_eq!(brotlied.headers()[header::CONTENT_ENCODING], "br");
        let br_etag = brotlied.headers()[header::ETAG]
            .to_str()
            .unwrap()
            .to_string();
        assert!(br_etag.contains("-br"));
        assert_ne!(br_etag, gzip_etag);
        let encoded =
            futures::executor::block_on(axum::body::to_bytes(brotlied.into_body(), usize::MAX))
                .unwrap();
        assert!(encoded.len() < body.len() / 2, "app.js should brotli well");
        let mut decoded = Vec::new();
        brotli::Decompressor::new(&encoded[..], 4096)
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded, body);
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, "br;q=0, gzip".parse().unwrap());
        let refused_br = asset_response(&headers, "application/javascript", body, "no-cache");
        assert_eq!(refused_br.headers()[header::CONTENT_ENCODING], "gzip");

        // gzip refused with q=0 (any spelling) stays raw; an explicit
        // gzip;q=0 beats a wildcard for gzip, but the wildcard still
        // permits brotli.
        for value in ["gzip;q=0", "gzip;q=0.0000"] {
            let mut headers = HeaderMap::new();
            headers.insert(header::ACCEPT_ENCODING, value.parse().unwrap());
            let refused = asset_response(&headers, "application/javascript", body, "no-cache");
            assert!(
                refused.headers().get(header::CONTENT_ENCODING).is_none(),
                "{value} must stay raw"
            );
        }
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, "*;q=1, gzip;q=0".parse().unwrap());
        let wildcard = asset_response(&headers, "application/javascript", body, "no-cache");
        assert_ne!(
            wildcard
                .headers()
                .get(header::CONTENT_ENCODING)
                .map(|v| v.to_str().unwrap()),
            Some("gzip"),
            "explicit gzip;q=0 must beat the wildcard"
        );
    }

    #[test]
    fn versioned_asset_urls_are_immutable_unversioned_revalidate() {
        let q = format!("v={}", crate::BUILD_ID);
        assert_eq!(
            asset_cache_control("app.js", Some(&q)),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(asset_cache_control("app.js", None), "no-cache");
        assert_eq!(
            asset_cache_control("app.js", Some("v=stale-build")),
            "no-cache"
        );
        // Service worker never immutable, even versioned.
        assert_eq!(asset_cache_control("sw.js", Some(&q)), "no-cache");
    }

    #[tokio::test]
    async fn pwa_start_url_and_font_etag_revalidate() {
        // Manifest start_url is /dashboard/ (empty wildcard path):
        // the shell, 200 — not the unknown-section 404.
        let manifest: serde_json::Value = serde_json::from_str(MANIFEST).unwrap();
        assert_eq!(manifest["start_url"], "/dashboard/");
        let resp = asset(
            Path(String::new()),
            axum::extract::RawQuery(None),
            HeaderMap::new(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.headers().contains_key(header::ETAG));

        // The font carries an ETag and 304s on revalidation like
        // every other embedded asset.
        let resp = asset(
            Path("fonts/material-symbols-outlined.woff2".to_string()),
            axum::extract::RawQuery(None),
            HeaderMap::new(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let etag = resp.headers()[header::ETAG].to_str().unwrap().to_string();
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, etag.parse().unwrap());
        let resp = asset(
            Path("fonts/material-symbols-outlined.woff2".to_string()),
            axum::extract::RawQuery(None),
            headers,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);

        // Unknown section with a matching shell ETag: a real 404 page,
        // never a bodyless 404 carrying the shell validator.
        let shell = dashboard_shell(&HeaderMap::new());
        let shell_etag = shell.headers()[header::ETAG].to_str().unwrap().to_string();
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, shell_etag.parse().unwrap());
        let resp = asset(
            Path("no-such-section".to_string()),
            axum::extract::RawQuery(None),
            headers,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert!(!resp.headers().contains_key(header::ETAG));
    }

    #[test]
    fn advertised_locales_are_exactly_the_served_packs() {
        // languages.json drives the picker; advertising a locale the binary
        // does not embed makes loadPack 404 and silently fall back to English
        // while the UI claims that language. Locale files stay on disk for
        // when a pack is actually wired into LOCALE_PACKS.
        let langs: serde_json::Value = serde_json::from_str(LANGUAGES_JSON).unwrap();
        let mut advertised: Vec<&str> = langs
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|l| l.get("code").and_then(|c| c.as_str()))
            .collect();
        advertised.sort_unstable();
        let mut served: Vec<&str> = LOCALE_PACKS.iter().map(|(c, _)| *c).collect();
        served.sort_unstable();
        assert_eq!(advertised, served);
    }

    #[test]
    fn sidebar_item_path_sections_are_served_routes() {
        // Every ITEM_PATH and PATH_ALIAS section in app.js must be in
        // DASHBOARD_SECTIONS or a refresh/deep link on that path JSON-404s in
        // asset() before the client router ever runs (free-tiers, radar, and
        // the usage/security/api-keys aliases). Scan the embedded app.js
        // instead of restating the list here, so a new alias cannot drift
        // from the server list unnoticed.
        let mut sections: Vec<&str> = Vec::new();
        for (start, end) in [
            ("const ITEM_PATH = {", "// Path for a nav item"),
            ("const PATH_ALIAS = {", "if (PATH_ALIAS[clean])"),
        ] {
            let from = APP_JS
                .find(start)
                .unwrap_or_else(|| panic!("app.js marker {start:?} moved; update this test"));
            let to = APP_JS[from..]
                .find(end)
                .unwrap_or_else(|| panic!("app.js marker {end:?} moved; update this test"))
                + from;
            for chunk in APP_JS[from..to].split("'/dashboard/").skip(1) {
                let section = chunk
                    .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
                    .next()
                    .unwrap_or("");
                if !section.is_empty() && !sections.contains(&section) {
                    sections.push(section);
                }
            }
        }
        // Guard the scan itself: if the markers above ever match the wrong
        // block, fail loudly instead of passing on an empty section list.
        for expected in ["usage", "security", "api-keys", "free-tiers", "changelog"] {
            assert!(
                sections.contains(&expected),
                "scan missed {expected}: {sections:?}"
            );
        }
        for section in sections {
            assert!(
                is_dashboard_route(section),
                "{section} must serve the shell"
            );
        }
        assert!(!is_dashboard_route("no-such-section"));
    }

    #[test]
    fn legacy_preset_migration_drops_control_and_bidi_names() {
        // cleanPresets must mirror the gateway's validate_stored_name
        // rejection (control + bidi-override characters) like it
        // already mirrors the built-in-name block: a legacy local
        // preset carrying one otherwise fails the one migration
        // PATCH forever instead of dropping with the local copy kept.
        let from = APP_JS
            .find("const cleanPresets")
            .expect("app.js cleanPresets marker moved; update this test");
        let block = &APP_JS[from..];
        let block = &block[..block
            .find("const patchRaw")
            .expect("app.js patchRaw marker moved; update this test")];
        for range in [
            "\\u0000-\\u001f",
            "\\u007f-\\u009f",
            "\\u202a-\\u202e",
            "\\u2066-\\u2069",
        ] {
            assert!(
                block.contains(range),
                "cleanPresets must drop preset names matching {range}"
            );
        }
    }

    #[test]
    fn legacy_migration_drops_lone_surrogate_strings() {
        // JSON.parse of a legacy localStorage copy preserves lone
        // surrogates and JSON.stringify re-emits the \udXXX escape,
        // but serde_json rejects it in the PATCH body parse, so one
        // such string deep in preset settings (or a preset name, nav
        // id, or default combo) failed the whole migration PATCH on
        // every load. The cleaners must drop the entry instead,
        // keeping the local copy for recovery.
        let from = APP_JS
            .find("const hasLoneSurrogate")
            .expect("app.js hasLoneSurrogate marker moved; update this test");
        let block = &APP_JS[from..];
        let block = &block[..block
            .find("const patch = (partial)")
            .expect("app.js patch marker moved; update this test")];
        for marker in [
            "0xd800",
            "0xdbff",
            "0xdc00",
            "0xdfff",
            "hasLoneSurrogate(id)",
            "hasLoneSurrogate(name)",
            "hasLoneSurrogate(settings)",
            "hasLoneSurrogate(prefs.default_combo)",
        ] {
            assert!(
                block.contains(marker),
                "legacy migration must drop lone-surrogate strings: missing {marker}"
            );
        }
    }

    #[test]
    fn legacy_migration_drops_overdeep_preset_settings() {
        // Preset settings nested past serde_json's 128-container
        // recursion limit (whole PATCH body, wrapper included) pass
        // cleanPresets' size check at a few hundred bytes, then the
        // gateway body parse rejects the one migration PATCH on
        // every load. cleanPresets must drop the entry instead,
        // keeping the local copy for recovery.
        let from = APP_JS
            .find("const settingsTooDeep")
            .expect("app.js settingsTooDeep marker moved; update this test");
        let block = &APP_JS[from..];
        let block = &block[..block
            .find("const patch = (partial)")
            .expect("app.js patch marker moved; update this test")];
        for marker in ["depth > 120", "settingsTooDeep(settings)"] {
            assert!(
                block.contains(marker),
                "legacy migration must drop over-deep preset settings: missing {marker}"
            );
        }
    }

    #[test]
    fn analytics_range_parses_ui_and_explicit_forms_and_rejects_junk() {
        // No param and `all` are the full durable window.
        for raw in [None, Some(""), Some("all"), Some("ALL")] {
            let r = parse_analytics_range(raw).unwrap();
            assert_eq!(r.label, "all");
            assert_eq!(r.window_ms, None);
        }
        // The Usage selector's bare numbers mean days; 1 is a rolling 24h.
        let r = parse_analytics_range(Some("1")).unwrap();
        assert_eq!(r.label, "1d");
        assert_eq!(r.window_ms, Some(86_400_000));
        let r = parse_analytics_range(Some("7d")).unwrap();
        assert_eq!(r.label, "7d");
        assert_eq!(r.window_ms, Some(7 * 86_400_000));
        assert_eq!(r.read_days, 8, "rolling 7d spans 8 calendar day files");
        let r = parse_analytics_range(Some("24h")).unwrap();
        assert_eq!(r.label, "24h");
        assert_eq!(r.window_ms, Some(86_400_000));
        // Junk is a 400, never a silent fall-back to all.
        for raw in ["bogus", "0", "0d", "-7d", "366d", "8761h", "7w", "1.5d"] {
            assert!(parse_analytics_range(Some(raw)).is_err(), "{raw} rejected");
        }
    }

    fn analytics_test_entry(
        ts_ms: u128,
        provider: Option<&str>,
        routed: Option<&str>,
        status: u16,
        prompt: u64,
        completion: u64,
    ) -> crate::state::RequestLogEntry {
        crate::state::RequestLogEntry {
            id: String::new(),
            ts_ms,
            model: routed.unwrap_or("combo-x").into(),
            combo: None,
            combo_known: true,
            routed_model: routed.map(str::to_string),
            provider: provider.map(str::to_string),
            account: None,
            requester: None,
            api_key_id: None,
            endpoint: "/v1/chat/completions".into(),
            reasoning_effort: None,
            client_ip: None,
            status,
            latency_ms: 10,
            tokens_saved: 0,
            compressed: false,
            prompt_tokens: prompt,
            completion_tokens: completion,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            neurons: 0.0,
            stream: false,
            selection_reason: None,
            is_fallback: None,
            request_id: String::new(),
        }
    }

    #[test]
    fn analytics_entries_merge_durable_and_ring_without_double_counting() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let now = crate::server::security::now_ms();
        let day = 86_400_000u128;

        // One entry in both sources (flushed), one only on disk (10 days old,
        // past ring/restart), one only in the ring (not yet flushed).
        // Just over a day old: inside 7d, outside the rolling 24h window
        // (an entry exactly 24h old is on the inclusive boundary).
        let both = analytics_test_entry(
            now - day - 60_000,
            Some("ollama"),
            Some("ollama/m"),
            200,
            10,
            5,
        );
        let disk_only =
            analytics_test_entry(now - 10 * day, Some("ollama"), Some("ollama/m"), 200, 20, 5);
        let ring_only =
            analytics_test_entry(now - 60_000, Some("ollama"), Some("ollama/m"), 200, 30, 5);

        let history_dir = dir.path().join("history");
        std::fs::create_dir_all(&history_dir).unwrap();
        for (seq, e) in [&both, &disk_only].iter().enumerate() {
            let record = crate::history::HistoryRecord::from_entry(e, seq as u64, 1);
            let file = history_dir.join(format!("{}.jsonl", crate::history::day_key(e.ts_ms)));
            use std::io::Write as _;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(file)
                .unwrap();
            writeln!(f, "{}", serde_json::to_string(&record).unwrap()).unwrap();
        }
        state.log_request(both);
        state.log_request(ring_only);

        let all = parse_analytics_range(Some("all")).unwrap();
        let (entries, durable, ring) = analytics_entries(&state, &all, now);
        assert_eq!((durable, ring), (2, 1));
        assert_eq!(entries.len(), 3, "flushed entry counted once, not twice");
        assert_eq!(
            entries.iter().map(|e| e.prompt_tokens).sum::<u64>(),
            60,
            "oldest first, all three windows' tokens"
        );

        // Rolling 7d excludes the 10-day-old disk entry but keeps both recent
        // sources merged.
        let week = parse_analytics_range(Some("7d")).unwrap();
        let (entries, durable, ring) = analytics_entries(&state, &week, now);
        assert_eq!((durable, ring), (1, 1));
        assert_eq!(entries.len(), 2);

        // 24h excludes yesterday's flushed entry too.
        let day_range = parse_analytics_range(Some("24h")).unwrap();
        let (entries, _, _) = analytics_entries(&state, &day_range, now);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].prompt_tokens, 30);
    }

    #[test]
    fn analytics_group_acc_matches_row_acc() {
        let now = crate::server::security::now_ms();
        let day_ms = 86_400_000u128;
        let entries = [
            analytics_test_entry(now - 60_000, Some("alpha"), Some("shared"), 200, 10, 5),
            analytics_test_entry(now - 50_000, Some("alpha"), Some("shared"), 200, 20, 5),
            analytics_test_entry(now - 40_000, Some("beta"), Some("shared"), 503, 30, 0),
            analytics_test_entry(now - day_ms - 60_000, None, None, 429, 40, 0),
        ];
        let mut row_acc = AnalyticsAcc::default();
        for e in &entries {
            row_acc.add_row(&AnalyticsRow::from(e));
        }
        let group = |provider: &str,
                     served: &str,
                     ts: u128,
                     status: u16,
                     requests: u64,
                     prompt: u64,
                     completion: u64| crate::history::AnalyticsGroup {
            provider: provider.into(),
            served_model: served.into(),
            day: (ts / day_ms) as i64,
            status,
            requests,
            prompt_tokens: prompt,
            completion_tokens: completion,
            latency_sum: 10 * requests,
            first_ts_ms: ts,
            last_ts_ms: ts,
            account: None,
            requester: None,
        };
        let mut group_acc = AnalyticsAcc::default();
        group_acc.add_group(&group("alpha", "shared", now - 50_000, 200, 2, 30, 10));
        group_acc.add_group(&group("beta", "shared", now - 40_000, 503, 1, 30, 0));
        group_acc.add_group(&group(
            "(unrouted)",
            "combo-x",
            now - day_ms - 60_000,
            429,
            1,
            40,
            0,
        ));
        assert_eq!(group_acc.prompt, row_acc.prompt);
        assert_eq!(group_acc.completion, row_acc.completion);
        assert_eq!(group_acc.ok, row_acc.ok);
        assert_eq!(group_acc.error_count, row_acc.error_count);
        assert_eq!(group_acc.errors, row_acc.errors);
        assert_eq!(group_acc.lat_sum, row_acc.lat_sum);
        assert_eq!(group_acc.daily, row_acc.daily);
        assert_eq!(group_acc.activity, row_acc.activity);
        assert_eq!(group_acc.weekly_tokens, row_acc.weekly_tokens);
        assert_eq!(group_acc.weekly_counts, row_acc.weekly_counts);
        assert_eq!(group_acc.providers, row_acc.providers);
        assert_eq!(group_acc.models, row_acc.models);
        assert_eq!(group_acc.by_provider.len(), row_acc.by_provider.len());
        assert_eq!(
            group_acc.by_model["alpha"]["shared"].0,
            row_acc.by_model["alpha"]["shared"].0
        );
        assert_eq!(group_acc.last_ts, row_acc.last_ts);
        assert_eq!(
            group_acc.failed_estimated_prompt,
            row_acc.failed_estimated_prompt
        );
        assert_eq!(group_acc.requesters, row_acc.requesters);
        assert_eq!(group_acc.accounts, row_acc.accounts);
        assert_eq!(group_acc.unattributed, row_acc.unattributed);
    }

    #[test]
    fn usage_analytics_reports_only_measured_metrics() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let now = crate::server::security::now_ms();
        // The same bare model name served by two providers, plus 4xx/5xx
        // errors: byModel must split by provider, and 5xx must name itself.
        for (i, (provider, routed, status)) in [
            ("alpha", "shared", 200),
            ("beta", "shared", 200),
            ("beta", "shared", 503),
            ("alpha", "other", 500),
            ("alpha", "other", 429),
        ]
        .into_iter()
        .enumerate()
        {
            state.log_request(analytics_test_entry(
                now - (10 - i as u128) * 1000,
                Some(provider),
                Some(routed),
                status,
                10,
                5,
            ));
        }
        let range = parse_analytics_range(Some("all")).unwrap();
        let body = usage_analytics_body(&state, &range, now);
        let summary = &body["summary"];
        assert_eq!(summary["totalRequests"], 5, "{body}");
        assert_eq!(summary["uniqueProviders"], 2);
        assert_eq!(summary["uniqueAccounts"], 0);
        assert_eq!(summary["unattributedRequests"], 5);
        assert_eq!(summary["uniqueApiKeys"], 0);
        assert_eq!(summary["promptTokens"], 20);
        assert_eq!(summary["failedEstimatedPromptTokens"], 30);
        assert_eq!(success_rate_pct(3, 1), 66.7);
        assert_eq!(summary["uniqueModels"], 3, "provider+model pairs");
        assert_eq!(body["modelNames"], serde_json::json!(["other", "shared"]));
        assert_eq!(summary["errorCount"], 3);
        assert!(
            summary.get("fallbackCount").is_none(),
            "no fallback event exists to count"
        );
        assert!(
            body.get("byServiceTier").is_none(),
            "hardcoded tier row removed"
        );

        let rows = body["byModel"].as_array().unwrap();
        assert_eq!(rows.len(), 3, "{rows:?}");
        let row = |provider: &str, model: &str| {
            rows.iter()
                .find(|r| r["provider"] == provider && r["model"] == model)
                .unwrap_or_else(|| panic!("{provider}/{model} row in {rows:?}"))
        };
        assert_eq!(row("alpha", "shared")["requests"], 1);
        assert_eq!(row("beta", "shared")["requests"], 2);
        assert_eq!(row("alpha", "other")["requests"], 2);

        let errors = body["errorBreakdown"].as_array().unwrap();
        for kind in ["http_429", "http_500", "http_503"] {
            assert!(
                errors
                    .iter()
                    .any(|e| e["errorType"] == kind && e["count"] == 1),
                "{kind} in {errors:?}"
            );
        }
        assert!(
            errors.iter().all(|e| e["errorType"] != "unclassified"),
            "5xx is a real class: {errors:?}"
        );
    }

    #[test]
    fn managed_combo_json_carries_tags_through_editor_save_and_export() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let combo: crate::server::combos_admin::ManagedCombo =
            serde_json::from_value(serde_json::json!({
                "name": "coding", "strategy": "priority", "enabled": true,
                "tags": ["team", "coding"],
                "targets": [{"target": "alpha/m", "enabled": true}],
            }))
            .unwrap();
        let saved = state.combos.try_upsert(combo).unwrap();

        let body = managed_combos_body(&state);
        let emitted = body
            .iter()
            .find(|c| c["name"] == "coding")
            .expect("managed combo emitted");
        assert_eq!(
            emitted["tags"],
            serde_json::json!(["team", "coding"]),
            "{emitted}"
        );

        // The page's JSON export is the emitted object minus `source`.
        let mut exported = emitted.clone();
        exported.as_object_mut().unwrap().remove("source");
        assert_eq!(exported["tags"], serde_json::json!(["team", "coding"]));

        // Editor save: hydrate from the emitted object, post the payload
        // shape combos.js builds; the stored tags must survive the save.
        let payload = serde_json::json!({
            "id": emitted["id"], "name": emitted["name"],
            "strategy": emitted["strategy"], "enabled": emitted["enabled"],
            "tags": emitted["tags"], "targets": emitted["targets"],
            "providers": emitted["providers"], "models": [],
        });
        let reparsed: crate::server::combos_admin::ManagedCombo =
            serde_json::from_value(payload).unwrap();
        state.combos.try_upsert(reparsed).unwrap();
        let stored = state.combos.get(&saved.id).unwrap();
        assert_eq!(stored.tags, vec!["team", "coding"], "save cannot wipe tags");
    }
}

#[cfg(test)]
mod free_tier_models_tests {
    use super::{free_tier_models, provider_catalog_body};
    use crate::state::AppState;
    use std::collections::HashSet;

    #[test]
    fn catalog_alias_spelled_hide_unlists_plain_search_row() {
        // Only the alias spelling is connected and hides `search`:
        // the plain `tavily` catalog row matches no connection and
        // falls back to registry seeds, which must not re-advertise
        // the refused surface. An unhidden search provider keeps it.
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        for (id, provider, hidden) in [
            ("conn-t", "tavily-search", vec!["search".to_string()]),
            ("conn-e", "exa", Vec::new()),
        ] {
            state
                .provider_connections
                .upsert(crate::server::providers_admin::ProviderConnection {
                    id: id.into(),
                    provider: provider.into(),
                    enabled: true,
                    hidden_models: hidden,
                    ..Default::default()
                })
                .unwrap();
        }
        let body = provider_catalog_body(&state);
        let models_of = |want: &str| -> Vec<String> {
            body["providers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == want)
                .unwrap_or_else(|| panic!("missing {want} catalog row"))["models"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|m| m.as_str().map(str::to_string))
                .collect()
        };
        assert!(
            !models_of("tavily")
                .iter()
                .any(|m| m.eq_ignore_ascii_case("search")),
            "plain row must not advertise alias-hidden search"
        );
        assert!(
            !models_of("tavily-search")
                .iter()
                .any(|m| m.eq_ignore_ascii_case("search"))
        );
        assert!(models_of("exa").iter().any(|m| m == "search"));
    }

    #[test]
    fn only_free_models_survive() {
        let catalog: HashSet<String> = ["@cf/meta/llama".to_string()].into_iter().collect();
        let merged_free =
            crate::free_catalog::merged_free_set(std::path::Path::new("/nonexistent"));
        let models = free_tier_models(
            &merged_free,
            "openrouter",
            vec![
                "openai/gpt-5".into(),
                "deepseek/deepseek-r1:free".into(),
                "some-model-free".into(),
                "@cf/meta/llama".into(),
            ],
            &catalog,
        );
        assert_eq!(
            models,
            vec![
                "@cf/meta/llama".to_string(),
                "deepseek/deepseek-r1:free".to_string(),
                "some-model-free".to_string(),
            ]
        );
    }
}

#[cfg(test)]
mod combo_usage_tests {
    use super::{combo_usage_index, combo_usage_json};
    use crate::server::combos_admin::{ComboTarget, ManagedCombo};
    use crate::state::AppState;

    fn target(spec: &str, pin: Option<&str>, subset: &[&str]) -> ComboTarget {
        ComboTarget {
            target: spec.to_string(),
            enabled: true,
            connection_id: pin.map(str::to_string),
            allowed_connection_ids: subset.iter().map(|id| id.to_string()).collect(),
            ..Default::default()
        }
    }

    fn store(state: &AppState, name: &str, targets: Vec<ComboTarget>) {
        state.combos.upsert(ManagedCombo {
            id: format!("combo_test_{name}"),
            name: name.to_string(),
            strategy: Some("priority".into()),
            providers: vec![],
            models: vec![],
            targets,
            enabled: true,
            default_model: None,
            tags: vec![],
            created_at_ms: 0,
            ..Default::default()
        });
    }

    fn store_id(state: &AppState, id: &str, name: &str, enabled: bool, targets: Vec<ComboTarget>) {
        // Mirrors are legacy stored state: write-time validation now
        // rejects a second combo under one name, so seed unchecked
        // (dispatch/usage must still handle mirrors already on disk).
        state.combos.seed_unchecked_for_tests(ManagedCombo {
            id: id.to_string(),
            name: name.to_string(),
            strategy: Some("priority".into()),
            providers: vec![],
            models: vec![],
            targets,
            enabled,
            default_model: None,
            tags: vec![],
            created_at_ms: 0,
            ..Default::default()
        });
    }

    fn combos_for(state: &AppState, provider: &str, connection: Option<&str>) -> Vec<String> {
        combo_usage_json(state, provider, connection)["combos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn combo_usage_index_matches_single_calls_and_snapshots_definitions() {
        // Batch regression: one index judging many providers must
        // return exactly what per-provider `combo_usage_json`
        // calls returned — same pin/subset verdicts, same sorted
        // combo order — and must judge from the definitions as
        // they stood when the index was built, not rescan the
        // store per query.
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        for (id, provider) in [("conn-b", "openai"), ("conn-c", "groq")] {
            state
                .provider_connections
                .upsert(crate::server::providers_admin::ProviderConnection {
                    id: id.into(),
                    provider: provider.into(),
                    enabled: true,
                    ..Default::default()
                })
                .unwrap();
        }
        // Nested: outer pin conn-c over an inner subset naming
        // conn-c — only conn-c of groq can serve alpha/inner.
        store(
            &state,
            "inner",
            vec![target("groq/llama", None, &["conn-c", "conn-d"])],
        );
        store(
            &state,
            "alpha",
            vec![target("inner", Some("conn-c"), &[])],
        );
        // Direct pin and direct subset on openai.
        store(
            &state,
            "zeta",
            vec![target("openai/gpt-4o", Some("conn-b"), &[])],
        );
        store(
            &state,
            "beta",
            vec![target("openai/gpt-4o-mini", None, &["conn-b", "conn-x"])],
        );

        let combo_usage = combo_usage_index(&state);
        // Exact verdicts and order, not just batch/single parity.
        assert_eq!(
            combo_usage(&state, "openai", None),
            serde_json::json!({ "count": 2, "combos": ["beta", "zeta"] })
        );
        assert_eq!(
            combo_usage(&state, "groq", None),
            serde_json::json!({ "count": 2, "combos": ["alpha", "inner"] })
        );
        for (provider, connection) in [
            ("openai", None),
            ("openai", Some("conn-b")),
            ("openai", Some("conn-a")),
            ("groq", None),
            ("groq", Some("conn-c")),
            ("groq", Some("conn-d")),
            ("groq", Some("conn-b")),
            ("anthropic", None),
        ] {
            assert_eq!(
                combo_usage(&state, provider, connection),
                combo_usage_json(&state, provider, connection),
                "batch verdict diverged for {provider}/{connection:?}"
            );
            // A repeated query on the same index is stable: no
            // visit budget or auto memo leaks between queries.
            assert_eq!(
                combo_usage(&state, provider, connection),
                combo_usage(&state, provider, connection),
                "batch verdict unstable for {provider}/{connection:?}"
            );
        }

        // Snapshot: a combo stored after the index was built is
        // invisible to it (definitions were derived once), while
        // a fresh single call sees it.
        store(
            &state,
            "late",
            vec![target("openai/gpt-4o", None, &[])],
        );
        assert_eq!(
            combo_usage(&state, "openai", None),
            serde_json::json!({ "count": 2, "combos": ["beta", "zeta"] }),
            "index rescanned definitions instead of using its snapshot"
        );
        assert!(
            combos_for(&state, "openai", None).contains(&"late".into()),
            "fresh single call must see the newly stored combo"
        );
    }

    #[test]
    fn combo_usage_matches_dispatch_innermost_wins() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // Inner pin B under outer pin A: dispatch serves B only.
        store(
            &state,
            "inner-pin",
            vec![target("openai/gpt-4o", Some("conn-b"), &[])],
        );
        store(
            &state,
            "outer-pin",
            vec![target("inner-pin", Some("conn-a"), &[])],
        );
        assert!(combos_for(&state, "openai", Some("conn-b")).contains(&"outer-pin".into()));
        assert!(!combos_for(&state, "openai", Some("conn-a")).contains(&"outer-pin".into()));
        // Inner subset under outer pin: pin AND subset both apply.
        store(
            &state,
            "inner-subset",
            vec![target("openai/gpt-4o-mini", None, &["conn-b", "conn-c"])],
        );
        store(
            &state,
            "outer-pin-subset",
            vec![target("inner-subset", Some("conn-b"), &[])],
        );
        assert!(combos_for(&state, "openai", Some("conn-b")).contains(&"outer-pin-subset".into()));
        assert!(
            !combos_for(&state, "openai", Some("conn-c")).contains(&"outer-pin-subset".into()),
            "subset sibling must not count when the pin narrows to conn-b"
        );
        // Pin outside the subset can never dispatch: counts for
        // neither the account nor the provider.
        // (Pin and subset arrive from different steps.)
        store(
            &state,
            "inner-subset-groq",
            vec![target("groq/llama", None, &["conn-b"])],
        );
        store(
            &state,
            "outer-pin-outside",
            vec![target("inner-subset-groq", Some("conn-a"), &[])],
        );
        assert!(!combos_for(&state, "groq", Some("conn-a")).contains(&"outer-pin-outside".into()));
        assert!(!combos_for(&state, "groq", None).contains(&"outer-pin-outside".into()));
        // Canonical provider token: `cf/model` counts for the
        // canonical provider dispatch resolves, not the raw token.
        store(
            &state,
            "canonical",
            vec![target("cf/@cf/meta/llama", Some("conn-cf"), &[])],
        );
        assert!(combos_for(&state, "cloudflare-ai", Some("conn-cf")).contains(&"canonical".into()));
        assert!(combos_for(&state, "cloudflare-ai", None).contains(&"canonical".into()));
        assert!(
            !combos_for(&state, "cloudflare-ai", Some("conn-other")).contains(&"canonical".into())
        );
    }

    #[test]
    fn combo_usage_counts_every_root_mirror_dispatch_may_serve() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // Two enabled managed mirrors of one name: dispatch serves
        // the first that fields a candidate, so both count.
        store_id(
            &state,
            "mirror-1",
            "mirrored",
            true,
            vec![target("openai/gpt-4o", None, &[])],
        );
        store_id(
            &state,
            "mirror-2",
            "mirrored",
            true,
            vec![target("groq/llama", None, &[])],
        );
        assert!(combos_for(&state, "openai", None).contains(&"mirrored".into()));
        assert!(
            combos_for(&state, "groq", None).contains(&"mirrored".into()),
            "second mirror must count: dispatch may serve it"
        );
        // Disabled managed + config mirror: config dispatches, the
        // disabled definition must not shadow it.
        store_id(
            &state,
            "shadow-1",
            "shadowed",
            false,
            vec![target("openai/gpt-4o", None, &[])],
        );
        state.config.combos.push(crate::config::ComboConfig {
            name: "shadowed".into(),
            providers: vec!["groq/llama".into()],
            ..Default::default()
        });
        assert!(combos_for(&state, "groq", None).contains(&"shadowed".into()));
        assert!(
            !combos_for(&state, "openai", None).contains(&"shadowed".into()),
            "disabled managed must not count beside a config mirror"
        );
        // Nested: only the first enabled mirror dispatches.
        store_id(
            &state,
            "nested-1",
            "nested-mirror",
            true,
            vec![target("openai/gpt-4o", None, &[])],
        );
        store_id(
            &state,
            "nested-2",
            "nested-mirror",
            true,
            vec![target("groq/llama", None, &[])],
        );
        store(
            &state,
            "outer-mirror",
            vec![target("nested-mirror", None, &[])],
        );
        assert!(combos_for(&state, "openai", None).contains(&"outer-mirror".into()));
        assert!(
            !combos_for(&state, "groq", None).contains(&"outer-mirror".into()),
            "nested second mirror never dispatches"
        );
    }

    #[test]
    fn combo_usage_generated_matrix_matches_expansion_contract() {
        // Generated sweep: target kind x pin x subset x combo/step
        // disabled, judged against an oracle written from the
        // dispatch contract (leaf head + innermost pin/subset,
        // unrestricted auto = roster membership, restricted auto =
        // pin/subset accounts with unknown ids counting as trail,
        // disabled combo/step still counts). A fix that only covers
        // one named repro fails somewhere in this matrix.
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        for (provider, model) in [("openai", "usage-model-free"), ("groq", "usage-model-paid")] {
            state.config.credentials.insert(
                provider.into(),
                crate::config::ProviderCredentials {
                    api_key: Some(format!("test-key-{provider}")),
                    model_list: vec![model.into()],
                    ..Default::default()
                },
            );
        }
        for (id, provider) in [
            ("conn-openai", "openai"),
            ("conn-groq", "groq"),
            ("conn-anthropic", "anthropic"),
        ] {
            state
                .provider_connections
                .upsert(crate::server::providers_admin::ProviderConnection {
                    id: id.into(),
                    provider: provider.into(),
                    enabled: true,
                    ..Default::default()
                })
                .unwrap();
        }
        // Roster truth from dispatch expansion itself.
        let best_roster: Vec<String> =
            crate::router::combo::resolve_candidates(&state, "auto/best")
                .iter()
                .map(|c| c.provider.clone())
                .collect();
        assert!(
            best_roster.contains(&"openai".to_string()),
            "{best_roster:?}"
        );
        assert!(best_roster.contains(&"groq".to_string()), "{best_roster:?}");
        assert!(!best_roster.contains(&"anthropic".to_string()));
        let free_dispatch: Vec<String> =
            crate::router::combo::resolve_candidates(&state, "auto/free")
                .iter()
                .map(|c| c.provider.clone())
                .collect();
        // Free usage membership, re-derived from its inputs (keyed
        // provider with a non-hidden zero-cost model); dispatch may
        // rank-cap it, usage must at least cover the dispatch roster.
        let free_member = |provider: &str| {
            state.providers_with_keys().iter().any(|id| id == provider)
                && state.models_for_provider(provider).iter().any(|model| {
                    !state.model_is_hidden(provider, model)
                        && crate::router::combo::is_free_model(&state, provider, model)
                })
        };
        assert!(free_member("openai"));
        assert!(!free_member("anthropic"));
        // Usage membership covers the whole dispatch roster (the
        // rank cap may drop a member provider, never the reverse).
        for provider in &free_dispatch {
            assert!(free_member(provider), "{provider} in {free_dispatch:?}");
        }

        let known_provider = |id: &str| match id {
            "conn-openai" => Some("openai"),
            "conn-groq" => Some("groq"),
            "conn-anthropic" => Some("anthropic"),
            _ => None,
        };
        // kind: 0 leaf openai, 1 leaf groq, 2 auto/best, 3 auto/free
        let expected = |kind: usize,
                        pin: Option<&str>,
                        subset: &[&str],
                        provider: &str,
                        connection: Option<&str>|
         -> bool {
            let pin_in_subset = pin.is_none_or(|pin| subset.is_empty() || subset.contains(&pin));
            let restricted_hit = |ids: &[&str], unknown_counts: bool| {
                pin_in_subset
                    && ids.iter().any(|id| match connection {
                        Some(wanted) => wanted == *id,
                        None => known_provider(id).map_or(unknown_counts, |p| p == provider),
                    })
            };
            match kind {
                0 | 1 => {
                    let head = if kind == 0 { "openai" } else { "groq" };
                    if provider != head {
                        return false;
                    }
                    match connection {
                        Some(id) => {
                            pin.is_none_or(|pin| pin == id)
                                && (subset.is_empty() || subset.contains(&id))
                        }
                        None => {
                            if let Some(pin) = pin {
                                restricted_hit(&[pin], true)
                            } else if subset.is_empty() {
                                true
                            } else {
                                restricted_hit(subset, true)
                            }
                        }
                    }
                }
                _ => {
                    if pin.is_none() && subset.is_empty() {
                        if kind == 2 {
                            best_roster.iter().any(|p| p == provider)
                        } else {
                            free_member(provider)
                        }
                    } else if let Some(pin) = pin {
                        restricted_hit(&[pin], false)
                    } else {
                        restricted_hit(subset, false)
                    }
                }
            }
        };

        // Legacy auto spellings canonicalize to the same roster.
        let specs: [(&str, usize); 6] = [
            ("openai/gpt-4o", 0),
            ("groq/llama", 1),
            ("auto/best", 2),
            ("auto/free", 3),
            ("auto/fast", 2),
            ("auto/best-free", 3),
        ];
        let pins: [Option<&str>; 4] = [
            None,
            Some("conn-openai"),
            Some("conn-groq"),
            Some("conn-unknown"),
        ];
        let subsets: [&[&str]; 4] = [
            &[],
            &["conn-openai"],
            &["conn-groq", "conn-openai"],
            &["conn-unknown"],
        ];
        let queries: [(&str, Option<&str>); 6] = [
            ("openai", None),
            ("openai", Some("conn-openai")),
            ("groq", None),
            ("groq", Some("conn-groq")),
            ("anthropic", None),
            ("anthropic", Some("conn-anthropic")),
        ];
        let mut cases = Vec::new();
        for (spec_idx, (spec, kind)) in specs.iter().enumerate() {
            let kind = *kind;
            for (pin_idx, pin) in pins.iter().enumerate() {
                for (subset_idx, subset) in subsets.iter().enumerate() {
                    for combo_enabled in [true, false] {
                        for step_enabled in [true, false] {
                            let name = format!(
                                "mx-{spec_idx}-{pin_idx}-{subset_idx}-{}-{}",
                                combo_enabled as u8, step_enabled as u8
                            );
                            let mut step = target(spec, *pin, subset);
                            step.enabled = step_enabled;
                            store_id(
                                &state,
                                &format!("id-{name}"),
                                &name,
                                combo_enabled,
                                vec![step],
                            );
                            cases.push((name, kind, *pin, *subset));
                        }
                    }
                }
            }
        }
        for (provider, connection) in queries {
            let got = combos_for(&state, provider, connection);
            for (name, kind, pin, subset) in &cases {
                assert_eq!(
                    got.contains(name),
                    expected(*kind, *pin, subset, provider, connection),
                    "{name} kind={kind} pin={pin:?} subset={subset:?} \
                     query=({provider},{connection:?})"
                );
            }
        }

        // Nested wrappers: the outer step's pin/subset restrict an
        // inner unrestricted auto / leaf step (innermost wins, so
        // the inner step's own restriction would override; here it
        // has none and inherits).
        store_id(
            &state,
            "id-mx-inner-auto",
            "mx-inner-auto",
            true,
            vec![target("auto/best", None, &[])],
        );
        store_id(
            &state,
            "id-mx-inner-leaf",
            "mx-inner-leaf",
            true,
            vec![target("openai/gpt-4o", None, &[])],
        );
        let mut nested_cases = Vec::new();
        for (inner, kind) in [("mx-inner-auto", 2usize), ("mx-inner-leaf", 0usize)] {
            for (pin_idx, pin) in pins.iter().enumerate() {
                for (subset_idx, subset) in subsets.iter().enumerate() {
                    let name = format!("mx-outer-{kind}-{pin_idx}-{subset_idx}");
                    // seed_unchecked: write-time validation rejects a
                    // step setting both pin and subset, but legacy
                    // stored rows (and pin/subset inherited across
                    // nesting) must still judge correctly.
                    store_id(
                        &state,
                        &format!("id-{name}"),
                        &name,
                        true,
                        vec![target(inner, *pin, subset)],
                    );
                    nested_cases.push((name, kind, *pin, *subset));
                }
            }
        }
        for (provider, connection) in queries {
            let got = combos_for(&state, provider, connection);
            for (name, kind, pin, subset) in &nested_cases {
                assert_eq!(
                    got.contains(name),
                    expected(*kind, *pin, subset, provider, connection),
                    "nested {name} pin={pin:?} subset={subset:?} \
                     query=({provider},{connection:?})"
                );
            }
        }
    }

    #[test]
    fn combo_usage_counts_stale_targets_mirror_against_dispatch_providers() {
        // Legacy/hand-edited row: dispatch expands `providers`
        // (targets are metadata matched by spec), so a provider
        // only in `providers` must count even when stale
        // `targets` omit it, at root and nested. The matched
        // target's pin still narrows its own spec; an unmatched
        // disabled target still counts (delete-warning trail).
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // Seed through combos.json + reload: write paths
        // normalize the mirror away, disk load (legacy /
        // hand-edited rows) does not.
        std::fs::write(
            dir.path().join("combos.json"),
            serde_json::json!([
                {
                    "id": "stale-1", "name": "stale", "strategy": "priority",
                    "providers": ["groq/llama", "openai/gpt-4o"],
                    "targets": [
                        {"target": "openai/gpt-4o", "enabled": true,
                         "connectionId": "conn-a"},
                        {"target": "anthropic/claude", "enabled": false,
                         "connectionId": "conn-anth"}
                    ],
                    "enabled": true
                },
                {
                    "id": "stale-2", "name": "stale-outer", "strategy": "priority",
                    "providers": [],
                    "targets": [{"target": "stale", "enabled": true}],
                    "enabled": true
                }
            ])
            .to_string(),
        )
        .unwrap();
        state.combos.reload();
        for name in ["stale", "stale-outer"] {
            assert!(combos_for(&state, "groq", None).contains(&name.into()), "{name} groq");
            assert!(combos_for(&state, "openai", Some("conn-a")).contains(&name.into()), "{name} pin");
            assert!(!combos_for(&state, "openai", Some("conn-b")).contains(&name.into()), "{name} pin narrows");
            assert!(combos_for(&state, "anthropic", Some("conn-anth")).contains(&name.into()), "{name} disabled trail");
        }
        // Restricted auto with an unknown pin: account-level trail
        // counts, provider-level must not count for every provider.
        store(&state, "auto-unknown-pin", vec![target("auto/best", Some("conn-gone"), &[])]);
        for provider in ["openai", "groq", "anthropic"] {
            assert!(!combos_for(&state, provider, None).contains(&"auto-unknown-pin".into()), "{provider}");
        }
        assert!(combos_for(&state, "openai", Some("conn-gone")).contains(&"auto-unknown-pin".into()));
    }

    #[test]
    fn combo_usage_counts_every_disabled_mirror() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // Root: two disabled mirrors, no enabled/config definition.
        // Re-enabling either makes it dispatch, so both count.
        store_id(
            &state,
            "dis-1",
            "disabled-mirrors",
            false,
            vec![target("openai/gpt-4o", None, &[])],
        );
        store_id(
            &state,
            "dis-2",
            "disabled-mirrors",
            false,
            vec![target("groq/llama", None, &[])],
        );
        assert!(combos_for(&state, "openai", None).contains(&"disabled-mirrors".into()));
        assert!(
            combos_for(&state, "groq", None).contains(&"disabled-mirrors".into()),
            "second disabled mirror must count"
        );
        // Nested: outer enabled, inner mirrors all disabled.
        store_id(
            &state,
            "ndis-1",
            "nested-disabled",
            false,
            vec![target("openai/gpt-4o", None, &[])],
        );
        store_id(
            &state,
            "ndis-2",
            "nested-disabled",
            false,
            vec![target("groq/llama", None, &[])],
        );
        store(
            &state,
            "outer-disabled",
            vec![target("nested-disabled", None, &[])],
        );
        assert!(combos_for(&state, "openai", None).contains(&"outer-disabled".into()));
        assert!(
            combos_for(&state, "groq", None).contains(&"outer-disabled".into()),
            "second nested disabled mirror must count"
        );
    }

    #[test]
    fn combo_usage_diamond_exhaustion_counts_as_used_never_unused() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // Diamond: each level repeats the level below 8 times, the
        // leaf serves groq only. Unbounded, the top root alone is
        // ~19M step visits for an openai query that never hits;
        // depth/cycle rules do not bound it.
        store(
            &state,
            "usage-diamond-0",
            vec![target("groq/llama", None, &[])],
        );
        for level in 1..=8 {
            store(
                &state,
                &format!("usage-diamond-{level}"),
                (0..8)
                    .map(|_| target(&format!("usage-diamond-{}", level - 1), None, &[]))
                    .collect(),
            );
        }
        let openai = combos_for(&state, "openai", None);
        // Small roots are fully examined within the budget and
        // accurately unused; roots the budget cannot finish count
        // as used, so the delete warning fails safe instead of
        // clearing an account an unexamined step may serve.
        assert!(!openai.contains(&"usage-diamond-0".into()), "{openai:?}");
        assert!(!openai.contains(&"usage-diamond-4".into()), "{openai:?}");
        assert!(openai.contains(&"usage-diamond-8".into()), "{openai:?}");
        // The groq verdict is a proven hit, found on the first
        // descent, not budget exhaustion.
        let groq = combos_for(&state, "groq", None);
        assert!(groq.contains(&"usage-diamond-8".into()), "{groq:?}");
        assert!(groq.contains(&"usage-diamond-0".into()), "{groq:?}");
    }

    #[test]
    fn combo_usage_exact_fit_budget_still_proves_unused() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // Exactly MAX_EXPANSION_VISITS groq steps: the walk
        // consumes the budget on its last step and still proves
        // openai unused. One step more is unprovable and must
        // count as used. Seeded unchecked: write-time validation
        // caps targets well below this legacy/hand-edited shape.
        let budget = crate::router::combo::MAX_EXPANSION_VISITS;
        store_id(
            &state,
            "exact-fit",
            "usage-exact-fit",
            true,
            (0..budget)
                .map(|_| target("groq/llama", None, &[]))
                .collect(),
        );
        assert!(
            !combos_for(&state, "openai", None).contains(&"usage-exact-fit".into()),
            "exact-fit walk must prove unused"
        );
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        store_id(
            &state,
            "over-budget",
            "usage-over-budget",
            true,
            (0..=budget)
                .map(|_| target("groq/llama", None, &[]))
                .collect(),
        );
        assert!(
            combos_for(&state, "openai", None).contains(&"usage-over-budget".into()),
            "unprovable walk must count as used"
        );
    }
}

#[cfg(test)]
mod provider_catalog_index_tests {
    use super::{
        connections_by_provider, endpoints_overview_body, free_tiers_body,
        matching_connections, model_cooling_kind_counts, provider_catalog_body,
        provider_quotas_body, quota_share_body, runtime_by_catalog_id,
    };
    use crate::server::capability_tags::{capability_tags_visible, CapabilityTagsIndex};
    use crate::server::providers_admin::ProviderConnection;
    use crate::state::AppState;

    fn conn(id: &str, provider: &str, enabled: bool) -> ProviderConnection {
        ProviderConnection {
            id: id.into(),
            provider: provider.into(),
            enabled,
            ..Default::default()
        }
    }

    fn runtime(id: &str, account_count: usize) -> crate::state::ProviderRuntime {
        crate::state::ProviderRuntime {
            id: id.into(),
            format: "openai".into(),
            has_key: false,
            in_flight: 0,
            cooldown_ms: 0,
            cooldown_reason: None,
            cooldown_scope: None,
            cooldown_model: None,
            cooling_accounts: 0,
            account_count,
        }
    }

    #[test]
    fn catalog_indexes_match_per_row_scans_and_snapshot_once() {
        // Matching: id + canonical groups merge back into store
        // order, exactly as the old per-row filter emitted them.
        let connections = vec![
            conn("a1", "anthropic", true),
            conn("c1", "claude", false),
            conn("a2", "anthropic", true),
            conn("o1", "openai", true),
        ];
        let by_provider = connections_by_provider(&connections);
        let ids = |rows: Vec<&ProviderConnection>| {
            rows.iter().map(|c| c.id.clone()).collect::<Vec<_>>()
        };
        assert_eq!(
            ids(matching_connections(&by_provider, "claude", "anthropic")),
            ["a1", "c1", "a2"]
        );
        assert_eq!(
            ids(matching_connections(&by_provider, "anthropic", "anthropic")),
            ["a1", "a2"]
        );
        assert!(matching_connections(&by_provider, "nope", "nope").is_empty());

        // Runtime: earliest snapshot entry wins, even when it only
        // suffix-matches and a later entry matches exactly.
        let runtimes = vec![
            runtime("x-openai", 1),
            runtime("openai", 2),
            runtime("a-b-c", 3),
            runtime("trail-", 4),
        ];
        let by_id = runtime_by_catalog_id(&runtimes);
        for query in ["openai", "x-openai", "b-c", "c", "", "nope"] {
            let scanned = runtimes
                .iter()
                .find(|r| r.id == query || r.id.ends_with(&format!("-{query}")));
            assert_eq!(
                by_id.get(query).copied().map(|r| r.id.as_str()),
                scanned.map(|r| r.id.as_str()),
                "runtime index diverged for {query:?}"
            );
        }
        assert_eq!(by_id["openai"].account_count, 1);

        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));

        // Prefixes: ambiguous legacy slugs, a custom override and
        // a provider outside the known set all judge identically
        // through the index and the per-query store methods.
        let known: Vec<String> = [
            "openai-compatible-ew",
            "anthropic-compatible-ew",
            "cloudflare-ai",
            "openai",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        state
            .provider_prefixes
            .apply(
                &[("cloudflare-ai".into(), Some("cfx".into()))],
                &known,
            )
            .unwrap();
        let prefixes = state.provider_prefixes.prefix_index(&known);
        for provider in known
            .iter()
            .map(String::as_str)
            .chain(["openai-compatible-zz", "anthropic", ""])
        {
            assert_eq!(
                prefixes.prefix_for(provider),
                state.provider_prefixes.prefix_for_known(provider, &known),
                "prefix diverged for {provider:?}"
            );
            assert_eq!(
                prefixes.default_prefix(provider),
                state.provider_prefixes.default_prefix_known(provider, &known),
                "default prefix diverged for {provider:?}"
            );
            assert_eq!(
                prefixes.is_custom(provider),
                state.provider_prefixes.is_custom(provider),
                "custom flag diverged for {provider:?}"
            );
        }
        assert_eq!(prefixes.default_prefix("openai-compatible-ew"), "openai-compatible-ew");
        // Snapshot: a later override edit is invisible to the index.
        state
            .provider_prefixes
            .apply(
                &[("cloudflare-ai".into(), Some("cfy".into()))],
                &known,
            )
            .unwrap();
        assert_eq!(prefixes.prefix_for("cloudflare-ai"), "cfx");
        assert_eq!(state.provider_prefixes.prefix_for("cloudflare-ai"), "cfy");

        // Capability tags: discovered metadata applies in
        // connection order (later enabled connection wins, disabled
        // ignored), exact override beats wildcard.
        let meta = |vision: Option<bool>, pdf: Option<bool>, tools: Option<bool>| {
            crate::registry::ModelMetadata {
                supports_vision: vision,
                supports_pdf: pdf,
                supports_tools: tools,
                ..Default::default()
            }
        };
        let mut first = conn("cap-1", "openai", true);
        first
            .model_metadata
            .insert("zz-test-model-1".into(), meta(Some(true), None, Some(false)));
        let mut second = conn("cap-2", "openai", true);
        second
            .model_metadata
            .insert("zz-test-model-1".into(), meta(Some(false), Some(true), None));
        let mut disabled = conn("cap-3", "openai", false);
        disabled.model_metadata.insert(
            "zz-test-model-1".into(),
            crate::registry::ModelMetadata {
                supports_reasoning: Some(true),
                ..Default::default()
            },
        );
        for connection in [first, second, disabled] {
            state.provider_connections.upsert(connection).unwrap();
        }
        let override_row = |provider: &str, capabilities| {
            crate::server::capability_overrides::CapabilityOverride {
                provider: provider.into(),
                model: "zz-test-model-1".into(),
                capabilities,
                updated_at_ms: 0,
            }
        };
        state
            .capability_overrides
            .upsert(override_row(
                "*",
                crate::registry::ModelMetadata {
                    supports_vision: Some(true),
                    supports_reasoning: Some(true),
                    ..Default::default()
                },
            ))
            .unwrap();
        state
            .capability_overrides
            .upsert(override_row(
                "openai",
                crate::registry::ModelMetadata {
                    supports_tools: Some(true),
                    ..Default::default()
                },
            ))
            .unwrap();
        let snapshot = state.provider_connections.all_unmasked();
        let tag_index = CapabilityTagsIndex::new(&state, &snapshot);
        let row = serde_json::json!({"id":"openai","serviceKinds":["llm"]});
        let models = vec!["zz-test-model-1".to_string()];
        assert_eq!(
            tag_index.tags_visible("openai", Some(&row), &models, None, true),
            ["llm", "vision", "image", "voice", "embedding", "tools", "pdf"]
        );
        for (provider, visible_only) in [
            ("openai", true),
            ("openai", false),
            ("openai-compatible-groq", false),
            ("groq", false),
            ("cloudflare-ai", false),
            ("nope", false),
        ] {
            assert_eq!(
                tag_index.tags_visible(provider, Some(&row), &models, None, visible_only),
                capability_tags_visible(&state, provider, Some(&row), &models, None, visible_only),
                "tags diverged for {provider} visible_only={visible_only}"
            );
        }
        // Snapshot: a later override edit is invisible to the index.
        state
            .capability_overrides
            .upsert(override_row(
                "openai",
                crate::registry::ModelMetadata {
                    supports_reasoning: Some(true),
                    ..Default::default()
                },
            ))
            .unwrap();
        assert_eq!(
            tag_index.tags_visible("openai", Some(&row), &models, None, true),
            ["llm", "vision", "image", "voice", "embedding", "tools", "pdf"]
        );
        assert!(
            capability_tags_visible(&state, "openai", Some(&row), &models, None, true)
                .contains(&"reasoning".to_string()),
            "fresh tag call must see the new override"
        );

        // Models: grouped candidates judge exactly like the store
        // scan (synced list authoritative, hidden removed, disabled
        // and other providers excluded).
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let mut synced = conn("synced", "openai", true);
        synced.synced_at_ms = 1;
        synced.synced_models = vec!["b-model".into(), "a-model".into()];
        synced.model_list = vec!["c-model".into()];
        synced.hidden_models = vec!["a-model".into()];
        let mut off = conn("off", "openai", false);
        off.model_list = vec!["disabled-model".into()];
        let mut other = conn("other", "groq", true);
        other.model_list = vec!["groq-model".into()];
        for connection in [synced, off, other] {
            state.provider_connections.upsert(connection).unwrap();
        }
        let snapshot = state.provider_connections.all_unmasked();
        let by_provider = connections_by_provider(&snapshot);
        let candidates: Vec<_> = by_provider["openai"]
            .iter()
            .map(|(_, c)| *c)
            .collect();
        assert_eq!(
            state.models_for_provider_from("openai", &candidates),
            ["b-model", "c-model"]
        );
        assert_eq!(
            state.models_for_provider_from("openai", &candidates),
            state.models_for_provider("openai")
        );
    }

    #[test]
    fn provider_catalog_body_rows_keep_order_counts_and_nodes() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let mut a1 = conn("a1", "anthropic", true);
        a1.api_key = Some("test-key".into());
        let c1 = conn("c1", "claude", false);
        let a2 = conn("a2", "anthropic", true);
        let g1 = conn("g1", "groq", false);
        let mut ew = conn("ew1", "openai-compatible-ew", true);
        ew.custom_kind = Some("openai".into());
        ew.api_type = Some("embeddings".into());
        ew.model_list = vec!["ew-model".into()];
        for connection in [a1, c1, a2, g1, ew] {
            state.provider_connections.upsert(connection).unwrap();
        }

        let body = provider_catalog_body(&state);
        assert_eq!(body, provider_catalog_body(&state), "catalog body unstable");
        let providers = body["providers"].as_array().unwrap();
        assert_eq!(body["total"], serde_json::json!(providers.len()));
        assert!(providers.len() > 300, "catalog rows: {}", providers.len());
        let row = |id: &str| {
            providers
                .iter()
                .find(|p| p["id"] == id)
                .unwrap_or_else(|| panic!("no catalog row for {id}"))
        };

        // Canonical matching keeps store order across both ids.
        let claude = row("claude");
        assert_eq!(claude["canonicalId"], "anthropic");
        assert_eq!(claude["connectionIds"], serde_json::json!(["a1", "c1", "a2"]));
        assert_eq!(claude["connectionId"], "a1");
        assert_eq!(claude["stats"]["total"], serde_json::json!(3));
        assert_eq!(claude["stats"]["connected"], serde_json::json!(2));
        assert_eq!(claude["hasKey"], true);
        assert_eq!(
            claude["models"],
            serde_json::json!(state.models_for_provider("claude"))
        );
        assert_eq!(
            row("anthropic")["connectionIds"],
            serde_json::json!(["a1", "a2"])
        );

        // All-disabled provider: no models advertised.
        let groq = row("groq");
        assert_eq!(groq["models"], serde_json::json!([]));
        assert_eq!(groq["connected"], false);
        assert_eq!(groq["stats"]["allDisabled"], true);

        // Compatible node rides the same prefix/tag indexes.
        let nodes = body["compatibleNodes"].as_array().unwrap();
        let node = nodes
            .iter()
            .find(|n| n["connectionId"] == "ew1")
            .expect("compatible node for ew1");
        assert_eq!(node["models"], serde_json::json!(["ew-model"]));
        assert_eq!(node["prefix"], "ew");
        assert_eq!(node["defaultPrefix"], "ew");
        assert_eq!(node["customPrefix"], false);
        assert!(
            node["capabilityTags"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t == "embedding"),
            "node tags: {}",
            node["capabilityTags"]
        );
    }

    #[test]
    fn free_tiers_body_rows_keep_counts_models_and_order() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let mut groq = conn("g1", "groq", true);
        groq.synced_at_ms = 1;
        groq.synced_models = vec!["zz:free".into(), "paid-zz".into()];
        let cerebras = conn("c1", "cerebras", false);
        for connection in [groq, cerebras] {
            state.provider_connections.upsert(connection).unwrap();
        }

        let body = free_tiers_body(&state);
        assert_eq!(body, free_tiers_body(&state), "free-tiers body unstable");
        let tiers = body["tiers"].as_array().unwrap();
        assert_eq!(
            body["summary"]["freeProviders"],
            serde_json::json!(tiers.len())
        );
        assert!(tiers.len() > 100, "free-tier rows: {}", tiers.len());
        assert_eq!(body["summary"]["connected"], serde_json::json!(1));
        assert_eq!(body["headlineTokensPerMonth"], serde_json::Value::Null);
        let row = |id: &str| {
            tiers
                .iter()
                .find(|t| t["provider"] == id)
                .unwrap_or_else(|| panic!("no free-tier row for {id}"))
        };

        // Connected rows sort first; synced list judged through the
        // grouped snapshot, only the free model shown.
        assert_eq!(tiers[0]["provider"], "groq");
        let groq = row("groq");
        assert_eq!(groq["connected"], true);
        assert_eq!(groq["enabledConnections"], serde_json::json!(1));
        assert_eq!(groq["totalConnections"], serde_json::json!(1));
        assert_eq!(groq["models"], serde_json::json!(["zz:free"]));
        assert!(
            groq["capabilityTags"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t == "llm"),
            "groq tags: {}",
            groq["capabilityTags"]
        );

        // All-disabled: counted, not connected, no models advertised.
        let cerebras = row("cerebras");
        assert_eq!(cerebras["connected"], false);
        assert_eq!(cerebras["enabledConnections"], serde_json::json!(0));
        assert_eq!(cerebras["totalConnections"], serde_json::json!(1));
        assert_eq!(cerebras["models"], serde_json::json!([]));

        // Unconnected row still listed from the catalog/free index.
        let openrouter = row("openrouter");
        assert_eq!(openrouter["connected"], false);
        assert_eq!(openrouter["totalConnections"], serde_json::json!(0));
    }

    #[test]
    fn provider_quotas_body_rows_keep_order_verdicts_and_counts() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let mut a1 = conn("a1", "anthropic", true);
        a1.api_key = Some("test-key-a1".into());
        a1.synced_at_ms = 1;
        a1.synced_models = vec!["m1".into()];
        let mut a2 = conn("a2", "anthropic", true);
        a2.api_key = Some("test-key-a2".into());
        let g1 = conn("g1", "groq", false);
        let o1 = conn("o1", "openai", true);
        for connection in [a1, a2, g1, o1] {
            state.provider_connections.upsert(connection).unwrap();
        }
        for ov in [
            crate::server::combos_admin::QuotaOverride {
                provider: "anthropic".into(),
                tier: Some("paid".into()),
                balance: Some(12.5),
                currency: Some("USD".into()),
                cutoff: Some(100.0),
                ..Default::default()
            },
            crate::server::combos_admin::QuotaOverride {
                provider: "zz-no-such-provider".into(),
                cutoff: Some(5.0),
                ..Default::default()
            },
        ] {
            state.quota_overrides.try_upsert(ov).unwrap();
        }

        let body = provider_quotas_body(&state);
        assert_eq!(body, provider_quotas_body(&state), "quotas body unstable");
        let accounts = body["accounts"].as_array().unwrap();
        assert_eq!(
            body["summary"]["total"],
            serde_json::json!(accounts.len())
        );
        assert_eq!(body["summary"]["disabled"], serde_json::json!(1));
        assert_eq!(body["summary"]["unavailable"], serde_json::json!(1));
        assert_eq!(body["summary"]["unknown"], serde_json::json!(1));
        assert!(
            body["summary"]["healthy"].as_u64().unwrap() >= 2,
            "summary: {}",
            body["summary"]
        );
        // Connection rows keep store order; the override-only row
        // renders last, after any key-only rows.
        let ids: Vec<_> = accounts
            .iter()
            .filter_map(|a| a["connectionId"].as_str())
            .collect();
        assert_eq!(ids, ["a1", "a2", "g1", "o1"]);
        assert_eq!(
            accounts.last().unwrap()["provider"],
            "zz-no-such-provider"
        );
        let row = |id: &str| {
            accounts
                .iter()
                .find(|a| a["connectionId"] == id)
                .unwrap_or_else(|| panic!("no quota row for {id}"))
        };

        // Siblings share the grouped count and the override row.
        for id in ["a1", "a2"] {
            let account = row(id);
            assert_eq!(account["verdict"], "available", "{id}: {account}");
            assert_eq!(account["severity"], "healthy");
            assert_eq!(account["sharedAccountCount"], serde_json::json!(2));
            assert_eq!(account["cutoff"], serde_json::json!(100.0));
            assert_eq!(account["tier"], "paid");
            assert_eq!(account["balance"], serde_json::json!(12.5));
            assert_eq!(account["concurrent"], serde_json::json!(0));
            assert_eq!(account["cooldownMs"], serde_json::json!(0));
        }
        let groq = row("g1");
        assert_eq!(groq["verdict"], "disabled");
        assert_eq!(groq["severity"], "disabled");
        assert_eq!(groq["sharedAccountCount"], serde_json::json!(1));
        assert_eq!(groq["cutoff"], serde_json::Value::Null);
        assert_eq!(groq["tier"], "unknown");
        let openai = row("o1");
        assert_eq!(openai["verdict"], "no-credential");
        assert_eq!(openai["severity"], "unavailable");
        assert_eq!(openai["sharedAccountCount"], serde_json::json!(1));

        let orphan = accounts.last().unwrap();
        assert_eq!(orphan["verdict"], "not-connected");
        assert_eq!(orphan["severity"], "unknown");
        assert_eq!(orphan["cutoff"], serde_json::json!(5.0));
    }
    #[test]
    fn endpoints_overview_body_counts_match_per_row_scans() {
        let dir = tempfile::tempdir().unwrap();
        let state = std::sync::Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let meta = |kind: &str, input: &[&str], output: &[&str]| crate::registry::ModelMetadata {
            kind: Some(kind.into()),
            input: Some(input.iter().map(|v| v.to_string()).collect()),
            output: Some(output.iter().map(|v| v.to_string()).collect()),
            supports_vision: Some(input.contains(&"image")),
            ..Default::default()
        };
        let mut a1 = conn("a1", "openai", true);
        a1.api_key = Some("test-key-a1".into());
        a1.synced_at_ms = 1;
        a1.synced_models = ["m1", "m2", "m3", "m4", "m5"]
            .iter()
            .map(|m| m.to_string())
            .collect();
        a1.model_metadata
            .insert("m1".into(), meta("chat", &["text"], &["text"]));
        a1.model_metadata
            .insert("m2".into(), meta("embedding", &["text"], &["embedding"]));
        a1.model_metadata
            .insert("m3".into(), meta("image", &["text", "image"], &["image"]));
        a1.model_metadata
            .insert("m4".into(), meta("transcription", &["audio"], &["text"]));
        a1.model_metadata
            .insert("m5".into(), meta("video", &["text"], &["video"]));
        // Sibling judged later in connection order: its metadata
        // re-kinds m2, so the indexed capabilities must apply it
        // after a1's, exactly as the per-model scan did.
        let mut a2 = conn("a2", "openai", true);
        a2.api_key = Some("test-key-a2".into());
        a2.synced_at_ms = 1;
        a2.model_metadata
            .insert("m2".into(), meta("rerank", &["text"], &["rerank"]));
        // Disabled: neither connected nor a metadata source.
        let mut g1 = conn("g1", "groq", false);
        g1.api_key = Some("test-key-g1".into());
        g1.synced_at_ms = 1;
        g1.synced_models = vec!["m6".into()];
        g1.model_metadata
            .insert("m6".into(), meta("embedding", &["text"], &["embedding"]));
        for connection in [a1, a2, g1] {
            state.provider_connections.upsert(connection).unwrap();
        }
        crate::server::admin::refresh_account_pool(&state, "openai");
        crate::server::admin::refresh_account_pool(&state, "groq");
        assert_eq!(state.models_for_provider("openai").len(), 5);
        assert_eq!(
            state.capabilities_for_model("openai", "m2").kind.as_deref(),
            Some("rerank")
        );

        let body = endpoints_overview_body(&state, "http://example.test/v1".into(), 20129);
        // localServer.id is time-derived; every other field is stable.
        let again = endpoints_overview_body(&state, "http://example.test/v1".into(), 20129);
        assert_eq!(body["endpoints"], again["endpoints"]);
        assert_eq!(body["modelsTotal"], again["modelsTotal"]);
        assert_eq!(body["active"]["public"], "http://example.test/v1");
        assert_eq!(body["active"]["local"], "http://localhost:20129/v1");

        // Expected counts by the old per-row scans, recomputed
        // here: registry walk with a linear connected scan,
        // models judged per provider, capabilities per model,
        // then a fresh filter pass per scheme.
        let connected: Vec<String> = state
            .provider_runtime_snapshot()
            .into_iter()
            .filter(|p| p.has_key)
            .map(|p| p.id)
            .collect();
        assert!(connected.contains(&"openai".to_string()), "{connected:?}");
        assert!(!connected.contains(&"groq".to_string()), "{connected:?}");
        let models_total = state
            .registry
            .ids()
            .iter()
            .filter(|id| connected.contains(id))
            .flat_map(|id| state.models_for_provider(id))
            .count();
        assert_eq!(body["modelsTotal"], serde_json::json!(models_total));
        assert!(models_total >= 5);
        let caps: Vec<_> = connected
            .iter()
            .flat_map(|id| {
                state
                    .models_for_provider(id)
                    .into_iter()
                    .map(|m| state.capabilities_for_model(id, &m))
                    .collect::<Vec<_>>()
            })
            .collect();
        let kind_count = |kind: &str| {
            caps.iter()
                .filter(|c| c.kind.as_deref() == Some(kind))
                .count()
        };
        let output_count = |out: &str| {
            caps.iter()
                .filter(|c| c.output.iter().any(|o| o == out) || c.kind.as_deref() == Some(out))
                .count()
        };
        let input_count = |inp: &str| {
            caps.iter()
                .filter(|c| c.input.iter().any(|i| i == inp))
                .count()
        };
        let chat_models = caps
            .iter()
            .filter(|c| match c.kind.as_deref() {
                Some("chat") => true,
                Some(_) => false,
                None => c.output.is_empty() || c.output.iter().any(|o| o == "text"),
            })
            .count();
        let edit_count = caps
            .iter()
            .filter(|c| {
                c.input.iter().any(|i| i == "image") && c.output.iter().any(|o| o == "image")
            })
            .count();
        let expected: std::collections::HashMap<&str, usize> = [
            ("chat", chat_models),
            ("responses", chat_models),
            ("completions", chat_models),
            ("messages", chat_models),
            ("embeddings", kind_count("embedding")),
            ("images-generations", output_count("image")),
            ("images-edits", edit_count),
            ("audio-transcriptions", input_count("audio")),
            ("audio-speech", output_count("audio")),
            ("music-generations", kind_count("music")),
            ("videos", output_count("video")),
            ("videos-generations", output_count("video")),
            ("search", kind_count("search")),
            ("count-tokens", chat_models),
            ("images-upscale", edit_count),
            ("audio-translations", input_count("audio")),
            ("speech-to-text", input_count("audio")),
            ("text-to-speech", output_count("audio")),
            ("ocr", kind_count("ocr")),
            ("rerank", kind_count("rerank")),
            ("moderations", kind_count("moderation")),
            ("batches", 0),
            ("files", 0),
            ("models-list", models_total),
        ]
        .into_iter()
        .collect();
        let endpoints = body["endpoints"].as_array().unwrap();
        assert_eq!(endpoints.len(), expected.len());
        for row in endpoints {
            let id = row["id"].as_str().unwrap();
            assert_eq!(
                row["models"],
                serde_json::json!(expected[id]),
                "endpoint {id} count diverged: {row}"
            );
        }
        // The fixture's own contribution is in there: rerank from
        // the sibling re-kind, one image edit, one audio input,
        // one video; the disabled groq embedding is not.
        assert!(expected["rerank"] >= 1);
        assert!(expected["images-edits"] >= 1);
        assert!(expected["audio-transcriptions"] >= 1);
        assert!(expected["videos"] >= 1);
    }

    #[test]
    fn stats_and_quota_share_counts_match_old_per_row_scans() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // Synced sibling pair: authoritative list, a model hidden
        // by each sibling, duplicates across siblings.
        let mut a1 = conn("a1", "openai", true);
        a1.api_key = Some("test-key-a1".into());
        a1.synced_at_ms = 1;
        a1.synced_models = vec!["b-model".into(), "a-model".into()];
        a1.model_list = vec!["c-model".into()];
        a1.hidden_models = vec!["a-model".into()];
        let mut a2 = conn("a2", "openai", true);
        a2.api_key = Some("test-key-a2".into());
        a2.model_list = vec!["d-model".into(), "b-model".into()];
        a2.hidden_models = vec!["d-model".into()];
        // Unsynced provider keeps registry seeds plus its declared
        // model; the disabled synced sibling (which would make
        // the list authoritative and hide the declared model)
        // must stay ignored.
        let mut g1 = conn("g1", "groq", true);
        g1.api_key = Some("test-key-g1".into());
        g1.model_list = vec!["zz-groq-model".into()];
        let mut g2 = conn("g2", "groq", false);
        g2.synced_at_ms = 1;
        g2.synced_models = vec!["disabled-only".into()];
        g2.hidden_models = vec!["zz-groq-model".into()];
        for connection in [a1, a2, g1, g2] {
            state.provider_connections.upsert(connection).unwrap();
        }

        // Stats model total: grouped counts, in list order with
        // the repeat counted again, against the old per-provider
        // models_for_provider scan (connectionless and unknown
        // providers included).
        let providers: Vec<String> = ["openai", "groq", "claude", "zz-nope", "openai"]
            .iter()
            .map(|id| id.to_string())
            .collect();
        let expected: Vec<usize> = providers
            .iter()
            .map(|id| state.models_for_provider(id).len())
            .collect();
        assert_eq!(expected[0], 2, "synced/hidden fixture: {expected:?}");
        assert!(expected[1] > 1, "registry seeds kept: {expected:?}");
        assert_eq!(state.model_counts_for_providers(&providers), expected);
        assert_eq!(
            state.model_counts_for_providers(&providers).iter().sum::<usize>(),
            expected.iter().sum::<usize>()
        );
        assert!(state.model_counts_for_providers(&[]).is_empty());

        // Stats circuit kinds: one pass against the three old
        // count_kind filter passes, unknown kind counted nowhere.
        let cooling_row = |kind: &'static str| crate::router::circuit::ModelCooldownRow {
            provider: "openai".into(),
            model: "b-model".into(),
            kind,
            connection_id: None,
            cooldown_remaining_ms: 1,
        };
        let rows = vec![
            cooling_row("model-cooldown"),
            cooling_row("model-ban"),
            cooling_row("account-model-cooldown"),
            cooling_row("model-cooldown"),
            cooling_row("model-ban"),
            cooling_row("model-ban"),
            cooling_row("zz-unknown-kind"),
        ];
        let count_kind = |kind: &str| rows.iter().filter(|r| r.kind == kind).count();
        assert_eq!(
            model_cooling_kind_counts(&rows),
            (
                count_kind("model-cooldown"),
                count_kind("account-model-cooldown"),
                count_kind("model-ban"),
            )
        );
        assert_eq!(model_cooling_kind_counts(&rows), (2, 1, 3));
        assert_eq!(model_cooling_kind_counts(&[]), (0, 0, 0));

        // Quota share: indexed live lookup against the old
        // per-override linear find, unknown provider included;
        // whole body recomputed the old way.
        for ov in [
            crate::server::combos_admin::QuotaOverride {
                provider: "openai".into(),
                rpm: Some(120),
                concurrent: Some(3),
                tier: Some("paid".into()),
                ..Default::default()
            },
            crate::server::combos_admin::QuotaOverride {
                provider: "groq".into(),
                ..Default::default()
            },
            crate::server::combos_admin::QuotaOverride {
                provider: "zz-nope".into(),
                rpm: Some(60),
                ..Default::default()
            },
        ] {
            state.quota_overrides.try_upsert(ov).unwrap();
        }
        let overrides = state.quota_overrides.list();
        let live = state.provider_runtime_snapshot();
        let keys = state.api_keys.list();
        let now_ms = crate::server::security::now_ms();
        let enabled_keys = keys.iter().filter(|k| k.is_active_at(now_ms)).count();
        let shares: Vec<serde_json::Value> = overrides
            .iter()
            .map(|o| {
                let rt = live.iter().find(|p| p.id == o.provider);
                let rpm = o.rpm.unwrap_or(crate::router::circuit::DEFAULT_RPM);
                serde_json::json!({
                    "provider": o.provider,
                    "sharedRpm": rpm,
                    "windowHits": state.rate.hit_count(&o.provider) as u64,
                    "keysInPool": enabled_keys,
                    "perKeyRpm": rpm.checked_div(enabled_keys as u64).unwrap_or(rpm),
                    "concurrent": o.concurrent.unwrap_or(6),
                    "inFlight": rt.map(|p| p.in_flight).unwrap_or(0),
                    "cooldownMs": rt.map(|p| p.cooldown_ms).unwrap_or(0),
                    "cooldownReason": rt.and_then(|p| p.cooldown_reason.clone()),
                    "tier": o.tier.clone().unwrap_or_else(|| "unknown".into()),
                })
            })
            .collect();
        assert_eq!(shares.len(), 3);
        assert_eq!(
            quota_share_body(&state),
            serde_json::json!({
                "shares": shares,
                "enabledKeys": enabled_keys,
                "totalKeys": keys.len(),
                "note": "the Rust gateway applies one shared budget per provider (rpm + concurrency); per-key split is advisory",
            })
        );
    }
}
