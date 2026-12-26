//! Operator model aliases (`modelAliases` in the TypeScript gateway).
//!
//! An alias maps a model string a client sends (`fast`, or a full
//! `provider/model` spelling) onto the model string that should actually
//! route. Aliases persist to `$DATA_DIR/model-aliases.json` as one flat
//! `{alias: target}` object and apply at the single parse entry point
//! ([`crate::state::AppState::parse_model`]), so chat, combos and
//! passthrough all see the same resolution. Chains are followed with a
//! small hop cap and cycle guard; an alias that would shadow the virtual
//! routers (`auto/…`, `combo/…`, `search/…`) is refused, because those
//! names are gateway machinery, not models.
//!
//! * `GET /v1/model-aliases` — the whole map.
//! * `PUT /v1/model-aliases` — `{alias, target}` for one entry
//!   (`target: null` or `""` deletes it), or
//!   `{aliases: {alias: target|null, …}}` for an atomic batch.
//!
//! Both are management-gated. A persistence failure is reported as an
//! error and the in-memory map is left unchanged.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crate::server::AppState;

pub const FILE_NAME: &str = "model-aliases.json";

/// Longest alias/target accepted. Model ids with provider prefixes and
/// date suffixes stay far below this; the cap only stops a corrupt or
/// hostile document from bloating every parse.
const MAX_LEN: usize = 300;
/// Alias chains longer than this are a configuration error, not routing.
const MAX_HOPS: usize = 8;

pub fn validate_alias(alias: &str, target: &str) -> Result<(), String> {
    for (label, value) in [("alias", alias), ("target", target)] {
        if value.is_empty() {
            return Err(format!("{label} must not be empty"));
        }
        if value.len() > MAX_LEN {
            return Err(format!("{label} is longer than {MAX_LEN} characters"));
        }
        if value.chars().any(|c| c.is_control()) {
            return Err(format!("{label} must not contain control characters"));
        }
        if value.chars().any(|c| c.is_whitespace()) {
            return Err(format!("{label} must not contain whitespace"));
        }
    }
    if alias == target {
        return Err("alias and target are identical".to_string());
    }
    // Wildcards are not implemented; accepting `gpt-*` stored a rule that
    // silently never matched.
    if alias.contains('*') {
        return Err("wildcard aliases are not supported".to_string());
    }
    let head = alias.split('/').next().unwrap_or("");
    if matches!(head, "auto" | "combo" | "search") {
        return Err(format!(
            "alias '{alias}' would shadow the {head}/ virtual router"
        ));
    }
    Ok(())
}

/// The persisted alias map.
pub struct ModelAliasStore {
    aliases: RwLock<BTreeMap<String, String>>,
    path: PathBuf,
    health: crate::StoreHealth,
}

impl ModelAliasStore {
    pub fn new(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE_NAME);
        let (raw, load_error, write_blocked) =
            crate::load_json_map_salvage::<String, _>(&path, |alias, target| {
                validate_alias(alias.trim(), target.trim()).is_ok()
            });
        // A hand-edited or stale file must not poison routing: keep only
        // entries that would pass today's validation.
        let mut aliases = BTreeMap::new();
        for (alias, target) in raw {
            let alias = alias.trim().to_string();
            let target = target.trim().to_string();
            if validate_alias(&alias, &target).is_err() {
                tracing::warn!(alias = %alias, "ignoring invalid stored model alias");
                continue;
            }
            aliases.insert(alias, target);
        }
        Self {
            aliases: RwLock::new(aliases),
            path,
            health: crate::StoreHealth::new(load_error, write_blocked),
        }
    }

    pub fn reload(&self) {
        match crate::read_regular_file_to_string(&self.path) {
            Ok(text) => match serde_json::from_str::<BTreeMap<String, String>>(&text) {
                Ok(value) => {
                    *self.aliases.write().unwrap_or_else(|e| e.into_inner()) = value;
                    self.health.clear_after_reload();
                }
                Err(e) => self.health.block_after_reload(format!(
                    "model-aliases.json is corrupt ({e}); writes blocked"
                )),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *self.aliases.write().unwrap_or_else(|e| e.into_inner()) = Default::default();
                self.health.clear_after_reload();
            }
            Err(e) => self.health.block_after_reload(format!(
                "model-aliases.json cannot be read ({e}); writes blocked"
            )),
        }
    }

    pub fn all(&self) -> BTreeMap<String, String> {
        self.aliases
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn len(&self) -> usize {
        self.aliases.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Follow the alias chain for `input`. Returns the final target, or
    /// `None` when `input` is not an alias. A cycle stops at the last
    /// name before it would repeat, so a bad map degrades to a model
    /// string that simply will not route instead of looping a request.
    pub fn resolve(&self, input: &str) -> Option<String> {
        let aliases = self.aliases.read().unwrap_or_else(|e| e.into_inner());
        let mut current = aliases.get(input.trim())?.clone();
        let mut seen: Vec<String> = vec![input.trim().to_string()];
        for _ in 0..MAX_HOPS {
            if seen.contains(&current) {
                // Stored cycle: fail honestly instead of routing an
                // intermediate name that may hit an unrelated model.
                return None;
            }
            seen.push(current.clone());
            match aliases.get(&current) {
                Some(next) => current = next.clone(),
                None => return Some(current),
            }
        }
        // Chain longer than MAX_HOPS: same honest failure.
        if aliases.contains_key(&current) {
            None
        } else {
            Some(current)
        }
    }

    /// Apply a batch of sets/deletes atomically: validate everything,
    /// persist, then swap the in-memory map.
    pub fn apply(&self, edits: &[(String, Option<String>)]) -> Result<usize, String> {
        let mut next = self.all();
        for (alias, target) in edits {
            let alias = alias.trim().to_string();
            match target.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                Some(target) => {
                    validate_alias(&alias, target)?;
                    next.insert(alias, target.to_string());
                }
                None => {
                    if alias.is_empty() {
                        return Err("alias must not be empty".to_string());
                    }
                    next.remove(&alias);
                }
            }
        }
        // Whole-map validation: no cycles, no chain over MAX_HOPS.
        for alias in next.keys() {
            let mut seen: Vec<String> = vec![alias.clone()];
            let mut current = alias.clone();
            while let Some(target) = next.get(&current) {
                if seen.contains(target) {
                    return Err(format!("alias '{alias}' forms a cycle"));
                }
                seen.push(target.clone());
                if seen.len() - 1 > MAX_HOPS {
                    return Err(format!(
                        "alias '{alias}' chain is longer than {MAX_HOPS} hops"
                    ));
                }
                current = target.clone();
            }
        }
        self.persist(&next)?;
        let count = next.len();
        *self.aliases.write().unwrap_or_else(|e| e.into_inner()) = next;
        Ok(count)
    }

    fn persist(&self, aliases: &BTreeMap<String, String>) -> Result<(), String> {
        self.health.check_persist("model alias store is read-only")?;
        let text = serde_json::to_string_pretty(aliases).map_err(|e| e.to_string())?;
        crate::write_secret_file(&self.path, &text).map_err(|e| e.to_string())
    }
}

pub fn router() -> axum::Router<Arc<AppState>> {
    use axum::routing::get;
    axum::Router::new().route("/v1/model-aliases", get(aliases_get).put(aliases_put))
}

fn require_management_or_reply(state: &Arc<AppState>, headers: &HeaderMap) -> Option<Response> {
    match crate::server::auth::require_management(state, headers) {
        Ok(()) => None,
        Err(error) => Some(error.into()),
    }
}

fn bad_request(message: String) -> Response {
    crate::errors::ApiError::new(400, message).into()
}

pub async fn aliases_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    (
        StatusCode::OK,
        Json(json!({ "aliases": state.model_aliases.all() })),
    )
        .into_response()
}

pub async fn aliases_put(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let body: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(error) => return bad_request(format!("invalid body: {error}")),
    };
    let mut edits: Vec<(String, Option<String>)> = Vec::new();
    if let Some(batch) = body.get("aliases").and_then(|v| v.as_object()) {
        for (alias, target) in batch {
            match target {
                serde_json::Value::Null => edits.push((alias.clone(), None)),
                serde_json::Value::String(t) => edits.push((alias.clone(), Some(t.clone()))),
                _ => return bad_request("alias targets must be strings or null".to_string()),
            }
        }
    } else if let Some(alias) = body.get("alias").and_then(|v| v.as_str()) {
        match body.get("target") {
            None | Some(serde_json::Value::Null) => edits.push((alias.to_string(), None)),
            Some(serde_json::Value::String(t)) => edits.push((alias.to_string(), Some(t.clone()))),
            _ => return bad_request("target must be a string or null".to_string()),
        }
    } else {
        return bad_request(
            "body must carry {alias, target} or {aliases: {alias: target|null}}".to_string(),
        );
    }
    let _gate = crate::server::admin::gate_apply_lock();
    {
        let current = state.model_aliases.all();
        let touches = edits.iter().any(|(alias, target)| {
            let alias = alias.trim();
            let before = current.get(alias);
            let after = target.as_deref().map(str::trim).filter(|t| !t.is_empty());
            if before.map(|t| t.as_str()) == after {
                return false;
            }
            crate::server::admin::model_spec_touches_internal(&state, alias)
                || before.is_some_and(|t| {
                    crate::server::admin::model_spec_touches_internal(&state, t)
                })
                || after.is_some_and(|t| {
                    crate::server::admin::model_spec_touches_internal(&state, t)
                })
                // Referrers judged on every spelling, against the
                // pre-batch map: a batch that simultaneously
                // retargets an internal alias to public and points
                // at it still 403s for admin (sabotage prevention,
                // deliberate over-gate; operator can split it).
                || current.iter().any(|(other_alias, other_target)| {
                    other_alias != alias
                        && (crate::server::admin::spec_spellings(other_target)
                            .iter()
                            .any(|sp| {
                                crate::server::admin::spec_spellings(alias)
                                    .iter()
                                    .any(|a| a == sp)
                            })
                            || crate::server::admin::model_spec_touches_internal(
                                &state,
                                other_target,
                            ) && state.model_aliases.resolve(other_alias).as_deref()
                                == Some(alias))
                })
        });
        if let Err(e) = crate::server::admin::internal_routing_gate(
            &state,
            &headers,
            touches,
            "changing a model alias for an internal provider connection",
        ) {
            return e.into();
        }
    }
    let applied = state.model_aliases.apply(&edits);
    drop(_gate);
    match applied {
        Ok(count) => {
            state.audit(
                "model_aliases.update",
                format!("edits={} total={count}", edits.len()),
                true,
            );
            aliases_get(State(state), headers).await
        }
        Err(error) => {
            state.audit("model_aliases.update", "failed".to_string(), false);
            bad_request(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chains_resolve_and_cycles_stop() {
        let dir = tempfile::tempdir().unwrap();
        let store = ModelAliasStore::new(dir.path());
        store
            .apply(&[
                ("fast".into(), Some("cheap".into())),
                ("cheap".into(), Some("acme/acme-large".into())),
            ])
            .unwrap();
        assert_eq!(store.resolve("fast").as_deref(), Some("acme/acme-large"));
        assert_eq!(store.resolve("acme/acme-large"), None);
        // Cycles and over-long chains are write errors.
        assert!(store
            .apply(&[
                ("loop-a".into(), Some("loop-b".into())),
                ("loop-b".into(), Some("loop-a".into())),
            ])
            .is_err());
        let long: Vec<(String, Option<String>)> = (0..10)
            .map(|i| (format!("hop{i}"), Some(format!("hop{}", i + 1))))
            .collect();
        assert!(store.apply(&long).is_err());
        // Persisted + reloaded.
        let reloaded = ModelAliasStore::new(dir.path());
        assert_eq!(reloaded.len(), 2);
        // Delete + validation.
        reloaded.apply(&[("fast".into(), None)]).unwrap();
        assert_eq!(reloaded.resolve("fast"), None);
        assert!(reloaded
            .apply(&[("auto/best".into(), Some("acme/x".into()))])
            .is_err());
        assert!(reloaded
            .apply(&[("same".into(), Some("same".into()))])
            .is_err());
    }

    #[test]
    fn wildcard_alias_is_rejected() {
        assert!(validate_alias("gpt-*", "openai/gpt-4o").is_err());
        assert!(validate_alias("fast", "my-combo").is_ok());
        assert!(validate_alias("fast", "auto/best-free").is_ok());
    }
}
