//! Anthropic-native handlers: `/v1/messages` (+ `count_tokens`).

use crate::core::chat_core::{handle_chat, ChatRequest};
use crate::errors::ApiError;
use crate::format::Format;
use crate::state::AppState;
use crate::server::body::ApiBytes;
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use serde_json::{json, Value};
use std::sync::Arc;
use std::net::SocketAddr;

/// `POST /v1/messages` — Anthropic wire format in/out.
pub async fn messages(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    bytes: ApiBytes,
) -> axum::response::Response {
    // Every error on this funnel renders in Anthropic's envelope: an
    // Anthropic SDK client cannot parse the OpenAI shape (see
    // `ApiError::to_json_for`).
    if let Err(e) = crate::server::auth::require(&state, &headers) {
        return e.into_response_for(Format::Claude);
    }
    if let Err(e) = crate::server::body::require_json_content_type(&headers) {
        return e.into_response_for(Format::Claude);
    }
    let mut body: Value = match crate::server::body::parse_json_body(&bytes.0) {
        Ok(b) => b,
        Err(e) => return e.into_response_for(Format::Claude),
    };
    let model = body.get("model").and_then(|m| m.as_str()).unwrap_or("").trim().to_string();
    if model.is_empty() {
        return ApiError::new(400, "missing required field: model").into_response_for(Format::Claude);
    }
    let stream = body.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
    // Secret redaction, same funnel rule as the OpenAI-shaped handlers.
    let (body, redaction) = crate::server::secret_redaction::mask_request_off_worker(
        state.clone(),
        headers.clone(),
        body,
        true,
        bytes.0.len(),
    )
    .await;
    let redaction = match redaction {
        Ok(outcome) => outcome,
        Err(e) => return e.into(),
    };
    let compression_header = headers
        .get("x-omniroute-compression")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let req = ChatRequest {
        inbound_format: Format::Claude,
        api_key: crate::server::auth::inference_key_of(&headers),
        body,
        model_str: model,
        stream,
        endpoint: "/v1/messages".into(),
        client_ip: Some(
            crate::server::auth::client_ip_trusted(remote, &headers, &state.config.trusted_proxies)
                .to_string(),
        ),
        reasoning_effort: None,
        requester: crate::server::auth::inference_requester(&state, &headers),
        api_key_id: crate::server::auth::inference_api_key_id(&state, &headers),
        compression_header,
        compression_pipeline_ran: false,
        session_id: crate::core::chat_core::session_id_from_headers(&headers),
        require_parameters: false,
        body_tokens: 0,
        forward_headers: crate::core::chat_core::protocol_headers_from(&headers),
    };
    let response = handle_chat(state, req).await;
    match redaction {
        Some(outcome) => crate::server::secret_redaction::restore_response(response, outcome),
        None => response,
    }
}

/// `POST /v1/messages/count_tokens` — local conservative estimation,
/// no upstream round-trip. Still scope-checked: a
/// restricted key must not learn which models it could size a prompt for.
pub async fn count_tokens(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: ApiBytes,
) -> axum::response::Response {
    let _ = &state;
    if let Err(e) = crate::server::auth::require(&state, &headers) {
        return e.into_response_for(Format::Claude);
    }
    if let Err(e) = crate::server::body::require_json_content_type(&headers) {
        return e.into_response_for(Format::Claude);
    }
    let body: Value = match crate::server::body::parse_json_body(&bytes.0) {
        Ok(b) => b,
        Err(e) => return e.into_response_for(Format::Claude),
    };
    // Validate like the real endpoint: bogus model / missing messages
    // is a 400 naming the parameter, not a confident 200 estimate.
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    if model.is_empty() {
        return ApiError::invalid_param("model", "model is required")
            .into_response_for(Format::Claude);
    }
    // A named combo / auto/* / alias has no provider prefix but is
    // a real target (the old provider-only check made the combo
    // scope branch below dead code).
    if state.parse_model(model).provider.is_none()
        && crate::router::combo::configured_members(&state, model).is_none()
        && !crate::core::chat_core::scope_target(&state, model).1
    {
        return ApiError::invalid_param("model", format!("unknown model: {model}"))
            .into_response_for(Format::Claude);
    }
    match body.get("messages") {
        Some(Value::Array(rows)) if !rows.is_empty() => {}
        _ => {
            return ApiError::invalid_param("messages", "messages must be a non-empty array")
                .into_response_for(Format::Claude)
        }
    }
    if let Some(entry) = crate::server::auth::model_access_entry(&state, &headers) {
        if let Some(model) = body.get("model").and_then(|m| m.as_str()) {
            let (target, is_combo) = crate::core::chat_core::scope_target(&state, model);
            let explicit_provider = state.parse_model(model).provider;
            if !state.api_keys.admits_model_checked(
                &entry,
                &target,
                is_combo,
                explicit_provider.is_some(),
            ) {
                return crate::errors::ApiError::model_not_allowed(&entry.name, model)
                    .into_response_for(Format::Claude);
            }
            if candidate_outside_scope(&state, &entry, model) {
                return crate::errors::ApiError::model_not_allowed(&entry.name, model)
                    .into_response_for(Format::Claude);
            }
        }
    }
    // Anthropic bills system + messages + tool definitions. The old
    // estimate counted only a string `system` and the messages, so an
    // array-of-blocks system prompt and every tool schema counted as
    // zero — a large undercount exactly where prompts are biggest.
    // Conservative estimator (media flat, CJK/code/JSON density)
    // instead of bytes/4, which undercounted images and CJK badly.
    let mut subset = serde_json::Map::new();
    for field in ["system", "messages", "tools", "tool_choice"] {
        if let Some(v) = body.get(field) {
            subset.insert(field.to_string(), v.clone());
        }
    }
    let tokens =
        crate::compression::estimate::estimate_value_tokens_official(&Value::Object(subset))
            .max(1);
    // Labelled estimate: this is a local count, not Anthropic's exact
    // count_tokens answer, and the client must be able to tell.
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({ "input_tokens": tokens, "omniroute_estimated": true })),
    )
        .into_response()
}


fn candidate_outside_scope(
    state: &AppState,
    entry: &crate::server::security::ApiKeyEntry,
    model: &str,
) -> bool {
    // Deny-whole on configured members, same verdict as chat:
    // hidden/schedule/free-lane pruning must not narrow the combo
    // for a scoped key, and an unprovable tail denies.
    if let Some(configured) = crate::router::combo::configured_members(state, model) {
        return configured.unprovable
            || configured.members.iter().any(|(provider, member)| {
                !state.api_keys.admits_candidate(entry, provider, member)
            });
    }
    let parsed = state.parse_model(model);
    match parsed.provider {
        Some(provider) => !state.api_keys.admits_candidate(entry, &provider, &parsed.model),
        // Bare model: judged by the providers that would serve it.
        // No serving candidate means nothing to widen; the target
        // check above already judged the bare id itself.
        None => crate::router::combo::resolve_candidates(state, model)
            .iter()
            .any(|candidate| {
                !state
                    .api_keys
                    .admits_candidate(entry, &candidate.provider, &candidate.model)
            }),
    }
}
