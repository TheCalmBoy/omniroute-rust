//! Model capability overrides (parity: TS
//! `src/app/api/model-capability-overrides/route.ts`).
//!
//! Capabilities are inferred from the registry heuristics, the models.dev
//! catalog and provider `/models` discovery — all of which can be wrong for
//! a newly published or relayed model, and a wrong context window makes the
//! fit filter skip (or over-admit) candidates. An operator override is the
//! correction: persisted to `$DATA_DIR/model-capability-overrides.json`,
//! applied **last** in [`crate::state::AppState::capabilities_for_model`],
//! so it beats inference and discovery alike.
//!
//! * `GET    /v1/model-capability-overrides` — list.
//! * `POST|PATCH /v1/model-capability-overrides` — merge one
//!   `{provider?, model, contextWindow?, maxOutputTokens?, input?,
//!   supportsVision?, supportsPdf?, supportsReasoning?, reasoningEfforts?,
//!   output?, supportsTools?, supportsStructuredOutput?}` (snake_case
//!   spellings accepted too) into any existing row for that
//!   provider/model: an absent field keeps its stored value, an explicit
//!   `null` clears it, a value replaces it. Both dashboard forms send
//!   only the fields they edited, so a whole-row replace wiped every
//!   capability the form did not show.
//!   An absent/`"*"` provider matches the model on every provider; an exact
//!   provider row wins over the wildcard.
//! * `DELETE /v1/model-capability-overrides` — body `{provider?, model}`.
//!   (Body, not path: model ids contain `/`.)
//!
//! Every handler sits behind [`crate::server::auth::require_management`].
//! A persistence failure is reported as an error and the in-memory list is
//! left unchanged — never a success the disk did not confirm.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crate::registry::ModelMetadata;
use crate::server::AppState;

/// One operator override. The capability fields reuse [`ModelMetadata`]'s
/// serde aliases (`contextWindow`, `supportsVision`, …) so the wire shape
/// matches the discovery metadata the dashboard already renders.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityOverride {
    /// Provider id, or `"*"`/absent for every provider serving `model`.
    #[serde(default = "wildcard")]
    pub provider: String,
    pub model: String,
    #[serde(flatten)]
    pub capabilities: ModelMetadata,
    #[serde(default)]
    pub updated_at_ms: u128,
}

fn wildcard() -> String {
    "*".to_string()
}

impl CapabilityOverride {
    fn normalized(mut self) -> Self {
        self.provider = self.provider.trim().to_string();
        if self.provider.is_empty() {
            self.provider = wildcard();
        }
        self.model = self.model.trim().to_string();
        self
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.model.is_empty() {
            return Err("missing required field: model".to_string());
        }
        if self.model.chars().count() > 200 {
            return Err("model is longer than 200 characters".to_string());
        }
        if self.provider.chars().count() > 100 {
            return Err("provider is longer than 100 characters".to_string());
        }
        let caps = &self.capabilities;
        for (name, value) in [
            ("contextWindow", caps.context_window),
            ("maxOutputTokens", caps.max_output_tokens),
        ] {
            if let Some(v) = value {
                if !(1..=100_000_000).contains(&v) {
                    return Err(format!("{name} must be between 1 and 100000000"));
                }
            }
        }
        if let Some(input) = &caps.input {
            if input.len() > 8
                || input
                    .iter()
                    .any(|m| !matches!(m.as_str(), "text" | "image" | "pdf" | "audio" | "video"))
            {
                return Err(
                    "input must list at most 8 of text|image|pdf|audio|video".to_string(),
                );
            }
        }
        if let Some(efforts) = &caps.reasoning_efforts {
            if efforts.len() > 16 || efforts.iter().any(|e| e.is_empty() || e.len() > 32) {
                return Err("reasoningEfforts must list at most 16 short names".to_string());
            }
        }
        if let Some(output) = &caps.output {
            if output.is_empty()
                || output.len() > 8
                || output.iter().any(|m| {
                    !matches!(
                        m.as_str(),
                        "text"
                            | "image"
                            | "audio"
                            | "video"
                            | "pdf"
                            | "music"
                            | "embedding"
                            | "rerank"
                            | "search"
                    )
                })
            {
                return Err(
                    "output must list 1-8 of text|image|audio|video|pdf|music|embedding|rerank|search"
                        .to_string(),
                );
            }
        }
        for (name, value) in [("format", &caps.format), ("kind", &caps.kind)] {
            if let Some(v) = value {
                if v.trim().is_empty() || v.chars().count() > 64 {
                    return Err(format!("{name} must be 1-64 characters"));
                }
            }
        }
        let any = caps.format.is_some()
            || caps.kind.is_some()
            || caps.context_window.is_some()
            || caps.max_output_tokens.is_some()
            || caps.input.is_some()
            || caps.supports_vision.is_some()
            || caps.supports_pdf.is_some()
            || caps.supports_reasoning.is_some()
            || caps.reasoning_efforts.is_some()
            || caps.output.is_some()
            || caps.supports_tools.is_some()
            || caps.supports_structured_output.is_some();
        if !any {
            return Err("an override needs at least one capability field".to_string());
        }
        Ok(())
    }
}

/// Persisted override list, same JSON-document pattern as combos/quotas.
pub struct CapabilityOverrideStore {
    overrides: RwLock<Vec<CapabilityOverride>>,
    path: PathBuf,
    health: crate::StoreHealth,
}

impl CapabilityOverrideStore {
    pub fn new(data_dir: &Path) -> Self {
        let path = data_dir.join("model-capability-overrides.json");
        let mut seen = std::collections::HashSet::new();
        let (overrides, load_error, write_blocked) =
            crate::load_json_array_salvage::<CapabilityOverride, _>(&path, |row| {
                row.validate().is_ok()
                    && seen.insert((row.provider.clone(), row.model.clone()))
            });
        let overrides = overrides
            .into_iter()
            .map(CapabilityOverride::normalized)
            .collect();
        Self {
            overrides: RwLock::new(overrides),
            path,
            health: crate::StoreHealth::new(load_error, write_blocked),
        }
    }

    pub fn reload(&self) {
        match crate::read_regular_file_to_string(&self.path) {
            Ok(text) => match serde_json::from_str::<Vec<CapabilityOverride>>(&text) {
                Ok(value) => {
                    *self.overrides.write().unwrap_or_else(|e| e.into_inner()) = value;
                    self.health.clear_after_reload();
                }
                Err(e) => self.health.block_after_reload(format!(
                    "model-capability-overrides.json is corrupt ({e}); writes blocked"
                )),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *self.overrides.write().unwrap_or_else(|e| e.into_inner()) = Default::default();
                self.health.clear_after_reload();
            }
            Err(e) => self.health.block_after_reload(format!(
                "model-capability-overrides.json cannot be read ({e}); writes blocked"
            )),
        }
    }

    pub fn list(&self) -> Vec<CapabilityOverride> {
        self.overrides
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The override for one provider/model: exact provider beats wildcard.
    pub fn get(&self, provider: &str, model: &str) -> Option<ModelMetadata> {
        let list = self.overrides.read().unwrap_or_else(|e| e.into_inner());
        list.iter()
            .find(|o| o.provider == provider && o.model == model)
            .or_else(|| list.iter().find(|o| o.provider == "*" && o.model == model))
            .map(|o| o.capabilities.clone())
    }

    fn persist(&self, list: &[CapabilityOverride]) -> Result<(), String> {
        self.health.check_persist("capability override store is read-only")?;
        // Unknown/future override fields on disk would be dropped by
        // this typed rewrite; refuse instead, like the sibling
        // stores (GAP6 G2). Known includes every ModelMetadata
        // alias spelling, so an aliased row still persists (and is
        // normalised to the canonical spelling). Boot salvage
        // rewrite still only runs after byte-for-byte quarantine.
        const KNOWN: &[&str] = &[
            "provider",
            "model",
            "updated_at_ms",
            "format",
            "api",
            "wireFormat",
            "context_window",
            "contextWindow",
            "contextLength",
            "context_length",
            "max_output_tokens",
            "maxOutputTokens",
            "max_tokens",
            "maxTokens",
            "input",
            "supports_vision",
            "supportsVision",
            "supports_pdf",
            "supportsPdf",
            "supports_reasoning",
            "supportsReasoning",
            "reasoning_efforts",
            "reasoningEfforts",
            "thinkingLevels",
            "output",
            "outputModalities",
            "output_modalities",
            "supports_tools",
            "supportsTools",
            "tool_call",
            "toolCall",
            "supports_structured_output",
            "supportsStructuredOutput",
            "structured_output",
            "structuredOutput",
            "kind",
            "type",
            "category",
        ];
        let unknown = crate::unknown_array_record_fields(&self.path, KNOWN, None);
        if !unknown.is_empty() {
            return Err(crate::unknown_fields_persist_error(
                "model-capability-overrides.json",
                &unknown,
            ));
        }
        let payload = serde_json::to_string_pretty(list)
            .map_err(|e| format!("serialize capability overrides failed: {e}"))?;
        crate::write_secret_file(&self.path, &payload)
            .map_err(|e| format!("write capability overrides failed: {e}"))
    }

    pub fn upsert(&self, entry: CapabilityOverride) -> Result<CapabilityOverride, String> {
        let mut entry = entry.normalized();
        entry.validate()?;
        entry.updated_at_ms = crate::server::security::now_ms();
        let mut list = self.list();
        match list
            .iter_mut()
            .find(|o| o.provider == entry.provider && o.model == entry.model)
        {
            Some(slot) => *slot = entry.clone(),
            None => list.push(entry.clone()),
        }
        self.persist(&list)?;
        *self.overrides.write().unwrap_or_else(|e| e.into_inner()) = list;
        Ok(entry)
    }

    /// Merge a partial JSON body into the row for its provider/model
    /// (creating it when absent). Absent = keep, `null` = clear, value =
    /// replace. Clearing every capability is refused by validation —
    /// removing the row is `DELETE`'s job, so a stray all-null body
    /// cannot silently drop an override. Returns the saved row and
    /// whether it was newly created.
    pub fn merge_patch(
        &self,
        body: &serde_json::Value,
    ) -> Result<(CapabilityOverride, bool), String> {
        let object = body
            .as_object()
            .ok_or_else(|| "override body must be a JSON object".to_string())?;
        let text_field = |name: &str| -> Result<Option<String>, String> {
            match object.get(name) {
                None | Some(serde_json::Value::Null) => Ok(None),
                Some(v) => v
                    .as_str()
                    .map(|t| Some(t.to_string()))
                    .ok_or_else(|| format!("{name} must be a string")),
            }
        };
        let provider = text_field("provider")?.unwrap_or_else(wildcard);
        let model = text_field("model")?.unwrap_or_default();
        let probe = CapabilityOverride {
            provider,
            model,
            capabilities: ModelMetadata::default(),
            updated_at_ms: 0,
        }
        .normalized();
        let mut list = self.list();
        let (mut entry, created) = match list
            .iter()
            .find(|o| o.provider == probe.provider && o.model == probe.model)
        {
            Some(existing) => (existing.clone(), false),
            None => (probe, true),
        };
        // First non-null spelling wins, in the order listed
        // (canonical snake_case first): `{contextWindow: null,
        // contextLength: N}` and `{contextLength: null,
        // contextWindow: N}` both land N, matching ModelMetadata
        // deserialization. All spellings null clears; none present
        // keeps. (Last-wins let a trailing null alias clear a real
        // value, and made precedence depend on list order alone.)
        fn apply<T: serde::de::DeserializeOwned>(
            object: &serde_json::Map<String, serde_json::Value>,
            names: &[&str],
            slot: &mut Option<T>,
        ) -> Result<(), String> {
            let mut present = false;
            for name in names {
                if let Some(value) = object.get(*name) {
                    present = true;
                    if !value.is_null() {
                        *slot = Some(
                            serde_json::from_value(value.clone())
                                .map_err(|e| format!("{name}: {e}"))?,
                        );
                        return Ok(());
                    }
                }
            }
            if present {
                *slot = None;
            }
            Ok(())
        }
        let caps = &mut entry.capabilities;
        apply(object, &["format", "api", "wireFormat"], &mut caps.format)?;
        apply(
            object,
            &["context_window", "context_length", "contextLength", "contextWindow"],
            &mut caps.context_window,
        )?;
        apply(
            object,
            &["max_output_tokens", "max_tokens", "maxTokens", "maxOutputTokens"],
            &mut caps.max_output_tokens,
        )?;
        apply(object, &["input"], &mut caps.input)?;
        apply(object, &["supports_vision", "supportsVision"], &mut caps.supports_vision)?;
        apply(object, &["supports_pdf", "supportsPdf"], &mut caps.supports_pdf)?;
        apply(
            object,
            &["supports_reasoning", "supportsReasoning"],
            &mut caps.supports_reasoning,
        )?;
        apply(
            object,
            &["reasoning_efforts", "thinkingLevels", "reasoningEfforts"],
            &mut caps.reasoning_efforts,
        )?;
        apply(object, &["output_modalities", "outputModalities", "output"], &mut caps.output)?;
        apply(
            object,
            &["supports_tools", "tool_call", "toolCall", "supportsTools"],
            &mut caps.supports_tools,
        )?;
        apply(
            object,
            &["supports_structured_output", "structured_output", "structuredOutput", "supportsStructuredOutput"],
            &mut caps.supports_structured_output,
        )?;
        // `kind` (aliases type/category, as in ModelMetadata
        // deserialization) was silently dropped by merge-patch.
        apply(object, &["kind", "type", "category"], &mut caps.kind)?;
        entry.validate()?;
        entry.updated_at_ms = crate::server::security::now_ms();
        match list
            .iter_mut()
            .find(|o| o.provider == entry.provider && o.model == entry.model)
        {
            Some(slot) => *slot = entry.clone(),
            None => list.push(entry.clone()),
        }
        self.persist(&list)?;
        *self.overrides.write().unwrap_or_else(|e| e.into_inner()) = list;
        Ok((entry, created))
    }

    pub fn remove(&self, provider: &str, model: &str) -> Result<bool, String> {
        let provider = if provider.trim().is_empty() {
            "*"
        } else {
            provider.trim()
        };
        let model = model.trim();
        let mut list = self.list();
        let before = list.len();
        list.retain(|o| !(o.provider == provider && o.model == model));
        if list.len() == before {
            return Ok(false);
        }
        self.persist(&list)?;
        *self.overrides.write().unwrap_or_else(|e| e.into_inner()) = list;
        Ok(true)
    }
}

/// Routes this module owns; merged in [`crate::server::build_router`].
pub fn router() -> axum::Router<Arc<AppState>> {
    use axum::routing::{delete, get};
    axum::Router::new()
        .route(
            "/v1/model-capability-overrides",
            get(list_get).post(upsert_post).patch(patch_post),
        )
        .route("/v1/model-capability-overrides", delete(remove_delete))
}

fn require_management_or_reply(state: &Arc<AppState>, headers: &HeaderMap) -> Option<Response> {
    match crate::server::auth::require_management(state, headers) {
        Ok(()) => None,
        Err(error) => Some(error.into()),
    }
}

/// `GET /v1/model-capability-overrides`
pub async fn list_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    (
        StatusCode::OK,
        Json(json!({ "overrides": state.capability_overrides.list() })),
    )
        .into_response()
}

/// `POST /v1/model-capability-overrides` — merge one partial override
/// into any existing row (absent keeps, `null` clears). The dashboard
/// forms send only edited fields; whole-row replace wiped the rest.
pub async fn upsert_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    merge_handler(state, headers, body, true)
}

/// `PATCH /v1/model-capability-overrides` — same merge, 200 on update.
pub async fn patch_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    merge_handler(state, headers, body, false)
}


fn capability_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    provider: &str,
) -> Option<Response> {
    let provider = provider.trim();
    let touches = if provider.is_empty() || provider == "*" {
        crate::server::admin::any_internal_connection(state)
    } else {
        crate::server::admin::internal_provider_touched(state, provider)
    };
    crate::server::admin::internal_routing_gate(
        state,
        headers,
        touches,
        "changing capability overrides for an internal provider connection",
    )
    .err()
    .map(Into::into)
}

fn merge_handler(
    state: Arc<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
    created_status: bool,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let value: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return crate::errors::ApiError::new(400, format!("invalid override: {e}")).into()
        }
    };
    let _gate = crate::server::admin::gate_apply_lock();
    {
        let provider = value
            .get("provider")
            .and_then(|v| v.as_str())
            .unwrap_or("*");
        if let Some(response) = capability_gate(&state, &headers, provider) {
            return response;
        }
    }
    match state.capability_overrides.merge_patch(&value) {
        Ok((saved, created)) => {
            state.audit(
                "capability_override.upsert",
                format!("provider={} model={}", saved.provider, saved.model),
                true,
            );
            let status = if created && created_status {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            (status, Json(json!({ "override": saved }))).into_response()
        }
        Err(message) => crate::errors::ApiError::new(400, message).into(),
    }
}

#[derive(Debug, Deserialize)]
struct RemoveRequest {
    #[serde(default)]
    provider: Option<String>,
    model: String,
}

/// `DELETE /v1/model-capability-overrides` — body `{provider?, model}`.
pub async fn remove_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let request: RemoveRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return crate::errors::ApiError::new(400, format!("invalid delete body: {e}")).into()
        }
    };
    let _gate = crate::server::admin::gate_apply_lock();
    if let Some(response) =
        capability_gate(&state, &headers, request.provider.as_deref().unwrap_or("*"))
    {
        return response;
    }
    match state
        .capability_overrides
        .remove(request.provider.as_deref().unwrap_or("*"), &request.model)
    {
        Ok(true) => {
            state.audit(
                "capability_override.remove",
                format!(
                    "provider={} model={}",
                    request.provider.as_deref().unwrap_or("*"),
                    request.model
                ),
                true,
            );
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        Ok(false) => crate::errors::ApiError::new(404, "capability override not found").into(),
        Err(message) => crate::errors::ApiError::new(500, message).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(provider: &str, model: &str, context: i64) -> CapabilityOverride {
        CapabilityOverride {
            provider: provider.into(),
            model: model.into(),
            capabilities: ModelMetadata {
                context_window: Some(context),
                ..Default::default()
            },
            updated_at_ms: 0,
        }
    }

    #[test]
    fn overrides_persist_and_exact_provider_beats_wildcard() {
        let dir = tempfile::tempdir().unwrap();
        let store = CapabilityOverrideStore::new(dir.path());
        store.upsert(entry("*", "m", 111)).unwrap();
        store.upsert(entry("alpha", "m", 222)).unwrap();
        assert_eq!(store.get("alpha", "m").unwrap().context_window, Some(222));
        assert_eq!(store.get("beta", "m").unwrap().context_window, Some(111));
        assert!(store.get("beta", "other").is_none());

        // Reload from disk: the rows survive a restart.
        let reloaded = CapabilityOverrideStore::new(dir.path());
        assert_eq!(reloaded.list().len(), 2);
        assert_eq!(reloaded.get("alpha", "m").unwrap().context_window, Some(222));

        assert!(reloaded.remove("alpha", "m").unwrap());
        assert_eq!(reloaded.get("alpha", "m").unwrap().context_window, Some(111));
        assert!(!reloaded.remove("alpha", "m").unwrap());
    }

    #[test]
    fn override_persist_preserves_unknown_fields_instead_of_dropping_them() {
        // Unknown/future fields in a stored row: a mutation must
        // refuse and leave the file byte-identical (and memory
        // unchanged), like the sibling stores, not silently drop
        // them in a typed rewrite. Alias spellings are known, so
        // they are not named as unknown.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model-capability-overrides.json");
        let stored = r#"[{"provider":"alpha","model":"m","contextWindow":100,"future_override_field":1},{"provider":"beta","model":"n","supportsVision":true,"future_override_field":2,"another_future_field":3}]"#;
        std::fs::write(&path, stored).unwrap();
        let store = CapabilityOverrideStore::new(dir.path());
        assert_eq!(store.list().len(), 2);
        let err = store.upsert(entry("alpha", "m", 200)).unwrap_err();
        for label in ["future_override_field", "another_future_field"] {
            assert!(err.contains(label), "{label} missing from {err}");
        }
        assert!(!err.contains("contextWindow"), "alias named unknown: {err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), stored);
        assert_eq!(
            store.get("alpha", "m").unwrap().context_window,
            Some(100),
            "memory unchanged"
        );
        // An alias-only document is known throughout: it persists.
        std::fs::write(
            &path,
            r#"[{"provider":"alpha","model":"m","contextLength":100,"thinkingLevels":["low"]}]"#,
        )
        .unwrap();
        let store = CapabilityOverrideStore::new(dir.path());
        store.upsert(entry("alpha", "m", 200)).unwrap();
        assert_eq!(store.get("alpha", "m").unwrap().context_window, Some(200));
    }

    #[test]
    fn an_override_needs_a_model_and_a_capability() {
        let dir = tempfile::tempdir().unwrap();
        let store = CapabilityOverrideStore::new(dir.path());
        assert!(store.upsert(entry("alpha", "  ", 100)).is_err());
        let empty = CapabilityOverride {
            provider: "alpha".into(),
            model: "m".into(),
            capabilities: ModelMetadata::default(),
            updated_at_ms: 0,
        };
        assert!(store.upsert(empty).is_err());
        assert!(store.upsert(entry("alpha", "m", 0)).is_err());
        assert!(store.list().is_empty(), "rejected rows must not be stored");
    }

    #[test]
    fn output_tools_and_structured_overrides_validate_and_apply() {
        let dir = tempfile::tempdir().unwrap();
        let store = CapabilityOverrideStore::new(dir.path());
        // camelCase dashboard spellings deserialize through the aliases.
        let entry: CapabilityOverride = serde_json::from_str(
            r#"{"provider":"alpha","model":"painter","output":["image"],
                "supportsTools":false,"supportsStructuredOutput":true}"#,
        )
        .unwrap();
        store.upsert(entry).unwrap();
        let metadata = store.get("alpha", "painter").unwrap();
        assert_eq!(metadata.output.as_deref(), Some(&["image".to_string()][..]));
        assert_eq!(metadata.supports_tools, Some(false));
        assert_eq!(metadata.supports_structured_output, Some(true));

        let mut caps = crate::registry::capabilities("alpha", "painter");
        caps.apply_metadata(&metadata);
        assert_eq!(caps.output, vec!["image"]);
        assert_eq!(caps.supports_tools, Some(false));
        assert_eq!(caps.supports_structured_output, Some(true));

        // Unknown output modality is refused, not stored.
        let bad: CapabilityOverride = serde_json::from_str(
            r#"{"provider":"alpha","model":"x","output":["hologram"]}"#,
        )
        .unwrap();
        assert!(store.upsert(bad).is_err());
        assert!(store.get("alpha", "x").is_none());
    }
    #[test]
    fn partial_merge_keeps_absent_fields_and_null_clears() {
        let dir = tempfile::tempdir().unwrap();
        let store = CapabilityOverrideStore::new(dir.path());
        let (saved, created) = store
            .merge_patch(&serde_json::json!({
                "provider": "alpha", "model": "m",
                "contextWindow": 1000, "supportsVision": true,
                "output": ["text"], "supportsTools": false
            }))
            .unwrap();
        assert!(created);
        assert_eq!(saved.capabilities.context_window, Some(1000));
        // Resilience-form shape: only the edited fields are sent. The
        // stored vision/output/tools values must survive.
        let (saved, created) = store
            .merge_patch(&serde_json::json!({
                "provider": "alpha", "model": "m", "maxOutputTokens": 42
            }))
            .unwrap();
        assert!(!created);
        assert_eq!(saved.capabilities.context_window, Some(1000));
        assert_eq!(saved.capabilities.max_output_tokens, Some(42));
        assert_eq!(saved.capabilities.supports_vision, Some(true));
        assert_eq!(saved.capabilities.supports_tools, Some(false));
        // Explicit null clears exactly that field.
        let (saved, _) = store
            .merge_patch(&serde_json::json!({
                "provider": "alpha", "model": "m", "supportsVision": null,
                "context_window": null
            }))
            .unwrap();
        assert_eq!(saved.capabilities.supports_vision, None);
        assert_eq!(saved.capabilities.context_window, None);
        assert_eq!(saved.capabilities.max_output_tokens, Some(42));
        // Clearing the last capability is refused and changes nothing.
        assert!(store
            .merge_patch(&serde_json::json!({
                "provider": "alpha", "model": "m", "maxOutputTokens": null,
                "output": null, "supportsTools": null
            }))
            .is_err());
        let kept = store.get("alpha", "m").unwrap();
        assert_eq!(kept.max_output_tokens, Some(42));
        // Wrong-typed values are a 400-class error, not a silent keep.
        assert!(store
            .merge_patch(&serde_json::json!({
                "provider": "alpha", "model": "m", "contextWindow": "big"
            }))
            .is_err());
    }

    #[test]
    fn duplicate_alias_spellings_do_not_fail_the_document() {
        // Flattened ModelMetadata: null contextLength beside a real
        // contextWindow (own /v1/models shape) parses, first
        // non-null wins (Eli B7).
        let row: CapabilityOverride = serde_json::from_str(
            r#"{"provider":"alpha","model":"m","contextLength":null,"contextWindow":128000}"#,
        )
        .unwrap();
        assert_eq!(row.capabilities.context_window, Some(128000));
        // Merge-patch path agrees on the same shape.
        let dir = tempfile::tempdir().unwrap();
        let store = CapabilityOverrideStore::new(dir.path());
        let (saved, _) = store
            .merge_patch(&serde_json::json!({
                "provider": "alpha", "model": "m",
                "contextLength": null, "contextWindow": 64000
            }))
            .unwrap();
        assert_eq!(saved.capabilities.context_window, Some(64000));
        let (saved, _) = store
            .merge_patch(&serde_json::json!({
                "provider": "alpha", "model": "m2", "contextLength": 32000
            }))
            .unwrap();
        assert_eq!(saved.capabilities.context_window, Some(32000));
    }
    #[test]
    fn merge_patch_first_non_null_alias_wins_and_kind_applies() {
        let dir = tempfile::tempdir().unwrap();
        let store = CapabilityOverrideStore::new(dir.path());
        // Null canonical spelling beside a real alias, either way.
        let (saved, _) = store
            .merge_patch(&serde_json::json!({
                "provider": "alpha", "model": "m",
                "contextWindow": null, "contextLength": 32000,
                "kind": "chat"
            }))
            .unwrap();
        assert_eq!(saved.capabilities.context_window, Some(32000));
        assert_eq!(saved.capabilities.kind.as_deref(), Some("chat"));
        // Conflicting spellings: canonical snake_case wins.
        let (saved, _) = store
            .merge_patch(&serde_json::json!({
                "provider": "alpha", "model": "m",
                "context_window": 111, "contextWindow": 222,
                "type": "embedding"
            }))
            .unwrap();
        assert_eq!(saved.capabilities.context_window, Some(111));
        assert_eq!(saved.capabilities.kind.as_deref(), Some("embedding"));
        // Kind-only override is a real override; clearing it with
        // every other field is refused like any last capability.
        let (saved, _) = store
            .merge_patch(&serde_json::json!({
                "provider": "alpha", "model": "kind-only", "category": "image"
            }))
            .unwrap();
        assert_eq!(saved.capabilities.kind.as_deref(), Some("image"));
    }
}
