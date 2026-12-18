//! Chat-family handlers: `/v1/chat/completions`, `/v1/completions`,
//! `/v1/responses`, plus the generic single-provider passthrough
//! (embeddings / rerank / moderations).

use crate::core::chat_core::{handle_chat, ChatRequest};
use crate::errors::ApiError;
use crate::format::Format;
use crate::registry::RegistryEntry;
use crate::server::body::ApiBytes;
use crate::state::AppState;
use axum::body::Bytes;
use axum::extract::Path;
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use serde_json::Value;
use std::net::SocketAddr;
use std::sync::Arc;

fn parse_body(bytes: &Bytes) -> Result<Value, ApiError> {
    serde_json::from_slice(bytes).map_err(|e| ApiError::new(400, format!("invalid JSON body: {e}")))
}

fn extract_model(body: &Value) -> Result<String, ApiError> {
    let model = body
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .trim();
    if model.is_empty() {
        return Err(ApiError::new(400, "missing required field: model"));
    }
    Ok(model.to_string())
}

fn stream_flag(body: &Value) -> bool {
    body.get("stream")
        .and_then(|s| s.as_bool())
        .unwrap_or(false)
}

/// `POST /v1/chat/completions`
pub async fn chat_completions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    bytes: ApiBytes,
) -> axum::response::Response {
    run(
        state,
        headers,
        remote,
        bytes.0,
        Format::OpenAI,
        "/v1/chat/completions",
    )
    .await
}

/// `POST /v1/completions` (legacy prompt shape)
pub async fn completions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    bytes: ApiBytes,
) -> axum::response::Response {
    run(
        state,
        headers,
        remote,
        bytes.0,
        Format::Completions,
        "/v1/completions",
    )
    .await
}

/// `POST /v1/responses`
pub async fn responses(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    bytes: ApiBytes,
) -> axum::response::Response {
    run(
        state,
        headers,
        remote,
        bytes.0,
        Format::OpenAIResponses,
        "/v1/responses",
    )
    .await
}

async fn run(
    state: Arc<AppState>,
    headers: HeaderMap,
    remote: SocketAddr,
    bytes: Bytes,
    inbound: Format,
    endpoint: &str,
) -> axum::response::Response {
    if let Err(e) = crate::server::auth::require(&state, &headers) {
        return e.into();
    }
    let body = match parse_body(&bytes) {
        Ok(b) => b,
        Err(e) => return e.into(),
    };
    let model = match extract_model(&body) {
        Ok(m) => m,
        Err(e) => return e.into(),
    };
    let stream = stream_flag(&body);
    let compression_header = headers
        .get("x-omniroute-compression")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let req = ChatRequest {
        inbound_format: inbound,
        api_key: crate::server::auth::bearer_of(&headers),
        body,
        model_str: model,
        stream,
        endpoint: endpoint.to_string(),
        client_ip: crate::core::chat_core::client_ip_from_headers(&headers, remote),
        reasoning_effort: None,
        requester: crate::server::auth::inference_requester(&state, &headers),
        compression_header,
        body_tokens: 0,
        session_id: crate::core::chat_core::session_id_from_headers(&headers),
    };
    handle_chat(state, req).await
}

/// Resolve the provider for passthrough endpoints, from (in priority order):
/// 1. `x-omniroute-provider` request header
/// 2. `model` field in the JSON body (`provider/model`)
/// 3. `model` form field in multipart bodies (`model=provider/...`)
fn resolve_passthrough_provider(
    state: &AppState,
    headers: &HeaderMap,
    bytes: &[u8],
) -> Result<(String, Option<String>), ApiError> {
    if let Some(p) = headers
        .get("x-omniroute-provider")
        .and_then(|v| v.to_str().ok())
    {
        let parsed = crate::model::parse_model(p);
        return Ok((
            parsed.provider.unwrap_or_else(|| p.to_string()),
            Some(parsed.model),
        ));
    }
    // try JSON first
    if let Ok(body) = serde_json::from_slice::<Value>(bytes) {
        if let Some(m) = body.get("model").and_then(|m| m.as_str()) {
            let parsed = parse_model_with_registry(state, m);
            if let Some(provider) = parsed.provider {
                return Ok((provider, Some(m.to_string())));
            }
        }
        return Err(ApiError::new(400, "passthrough endpoints require a 'provider/model' model string or an x-omniroute-provider header"));
    }
    // multipart form-data: find name="model"
    let ct = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if ct.starts_with("multipart/form-data") {
        if let Some(m) = extract_multipart_model(bytes) {
            let parsed = parse_model_with_registry(state, &m);
            if let Some(provider) = parsed.provider {
                return Ok((provider, Some(m)));
            }
        }
        return Err(ApiError::new(400, "multipart requests need a model form field like 'provider/model' or an x-omniroute-provider header"));
    }
    Err(ApiError::new(400, "passthrough endpoints require a 'provider/model' model string or an x-omniroute-provider header"))
}

/// Crude multipart scan: find the `model` field value in a multipart body.
fn extract_multipart_model(body: &[u8]) -> Option<String> {
    let marker = b"name=\"model\"";
    let idx = body.windows(marker.len()).position(|w| w == marker)?;
    let after = &body[idx + marker.len()..];
    // skip past the header separator, the value runs until CRLF
    let b = after;
    // skip past the header separator (CRLF CRLF), then the value runs until CRLF
    let sep = b.windows(4).position(|w| w == b"\r\n\r\n")?;
    let mut value: Vec<u8> = Vec::new();
    let mut i = sep + 4;
    while i < b.len() {
        if b[i] == b'\r' && i + 1 < b.len() && b[i + 1] == b'\n' {
            break;
        }
        value.push(b[i]);
        i += 1;
    }
    let s = String::from_utf8_lossy(&value).to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Replace the value of one multipart field in place, leaving every other byte
/// (including the file part and the boundary) untouched.
///
/// Returns `None` when the field is absent or the framing is not the
/// `name="x"` / CRLF-CRLF / value / CRLF shape this scan understands, so the
/// caller can fall back to relaying the original body rather than risk
/// corrupting it.
fn rewrite_multipart_field(body: &[u8], field: &str, new_value: &str) -> Option<Vec<u8>> {
    let marker = format!("name=\"{field}\"");
    let idx = body
        .windows(marker.len())
        .position(|w| w == marker.as_bytes())?;
    let sep_rel = body[idx..].windows(4).position(|w| w == b"\r\n\r\n")?;
    let val_start = idx + sep_rel + 4;
    let val_len = body[val_start..].windows(2).position(|w| w == b"\r\n")?;
    let mut out = Vec::with_capacity(body.len() + new_value.len());
    out.extend_from_slice(&body[..val_start]);
    out.extend_from_slice(new_value.as_bytes());
    out.extend_from_slice(&body[val_start + val_len..]);
    Some(out)
}

/// Whether a multipart body carries a part with this field name.
fn multipart_has_field(body: &[u8], field: &str) -> bool {
    let marker = format!("name=\"{field}\"");
    body.windows(marker.len()).any(|w| w == marker.as_bytes())
}

fn auth_headers_for(
    state: &AppState,
    entry: &RegistryEntry,
    provider: &str,
) -> Vec<(String, String)> {
    let mut req_headers: Vec<(String, String)> =
        vec![("content-type".into(), "application/json".into())];
    // Provider-level credential for passthrough routes (no account is
    // selected here). `AuthHeader::None` still sends nothing, and a
    // blank key never becomes an empty Bearer.
    crate::upstream::executor::push_auth_header(
        &mut req_headers,
        entry.auth_header,
        state.api_key_for(provider).as_deref(),
    );
    for (k, v) in &entry.extra_headers {
        if crate::upstream::executor::is_auth_header_name(k)
            || req_headers.iter().any(|(name, _)| name.eq_ignore_ascii_case(k))
        {
            continue;
        }
        req_headers.push((k.clone(), v.clone()));
    }
    req_headers
}

async fn forward_single_provider(
    state: Arc<AppState>,
    provider: String,
    sub: &'static str,
    bytes: Bytes,
    content_type: Option<String>,
    method: reqwest::Method,
) -> axum::response::Response {
    let Some(entry) = state.registry.get(&provider) else {
        return ApiError::new(404, format!("unknown provider '{provider}'")).into_response();
    };
    let Some(base) = state.base_url_for(&state.registry, &provider) else {
        return ApiError::new(
            500,
            format!("no upstream configured for provider '{provider}'"),
        )
        .into_response();
    };
    let url = format!(
        "{}/{}",
        base.trim_end_matches('/'),
        sub.trim_start_matches('/')
    );

    let mut req_headers: Vec<(String, String)> = auth_headers_for(&state, &entry, &provider);
    // preserve the client's content-type when it is not plain JSON
    if let Some(ct) = content_type {
        req_headers.retain(|(k, _)| k != "content-type");
        req_headers.push(("content-type".into(), ct));
    }

    let body = if bytes.is_empty() { None } else { Some(bytes) };
    match state
        .upstream
        .execute(
            &url,
            method,
            req_headers,
            body,
            state.config.request_timeout_ms,
        )
        .await
    {
        Ok(r) => {
            let status = r.status();
            let ct = r
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_string();
            // Stream the body through: buffering it whole was unbounded,
            // and a read error now surfaces to the client instead of an
            // empty 200 body.
            let mut out = axum::http::Response::builder().status(status);
            out = out.header("content-type", ct);
            out.body(axum::body::Body::from_stream(r.bytes_stream())).unwrap()
        }
        Err(e) => ApiError::new(502, format!("network error: {e}")).into_response(),
    }
}

/// parse_model extended with the live registry (dynamic `openai-compatible-*`
/// families are registry ids, not static aliases).
fn parse_model_with_registry(state: &AppState, model: &str) -> crate::model::ParsedModel {
    let parsed = crate::model::parse_model(model);
    if parsed.provider.is_none() {
        if let Some(idx) = model.find('/') {
            let (prov, rest) = model.split_at(idx);
            if !prov.is_empty() && state.registry.contains(prov) {
                return crate::model::ParsedModel {
                    provider: Some(prov.to_string()),
                    model: rest[1..].to_string(),
                    extended_context: parsed.extended_context,
                    is_alias: false,
                };
            }
        }
    }
    parsed
}

async fn passthrough(
    state: Arc<AppState>,
    headers: HeaderMap,
    bytes: Bytes,
    sub: &'static str,
) -> axum::response::Response {
    if let Err(e) = crate::server::auth::require(&state, &headers) {
        return e.into();
    }
    // provider resolution: header override first, then body
    if let Some(p) = headers
        .get("x-omniroute-provider")
        .and_then(|v| v.to_str().ok())
    {
        let parsed = crate::model::parse_model(p);
        let provider = parsed.provider.unwrap_or_else(|| p.to_string());
        // Provider-only passthrough: the whole provider is the target, so a
        // restricted key must name it on the allow list (`provider/…` counts).
        if let Some(entry) = crate::server::auth::model_access_entry(&state, &headers) {
            // Provider-only passthrough: the header names a whole provider, so
            // judge it as "any model of this provider" — an allow entry whose
            // provider half matches (exact id, or the provider prefix of a
            // bare model entry).
            if !state.api_keys.admits_provider(&entry, &provider) {
                return crate::errors::ApiError::model_not_allowed(&entry.name, &provider).into();
            }
        }
        return forward_single_provider(state, provider, sub, bytes, None, reqwest::Method::POST)
            .await;
    }
    let body = match parse_body(&bytes) {
        Ok(b) => b,
        Err(e) => return e.into(),
    };
    let model = match extract_model(&body) {
        Ok(m) => m,
        Err(e) => return e.into(),
    };
    let parsed = parse_model_with_registry(&state, &model);
    let Some(provider) = parsed.provider else {
        return ApiError::new(400, "passthrough endpoints require a 'provider/model' model string or an x-omniroute-provider header").into();
    };
    // Same allow-list verdict as the chat funnel, judged on the full
    // `provider/model` id the dispatch will use.
    if let Some(entry) = crate::server::auth::model_access_entry(&state, &headers) {
        if !state
            .api_keys
            .admits_model(&entry, &format!("{provider}/{}", parsed.model), false)
        {
            return crate::errors::ApiError::model_not_allowed(&entry.name, &model).into();
        }
    }
    forward_single_provider(
        state,
        provider,
        sub,
        Bytes::from(body.to_string()),
        None,
        reqwest::Method::POST,
    )
    .await
}

// thin wrappers: JSON passthrough surfaces
macro_rules! json_passthrough_handler {
    ($fn_name:ident, $sub:literal) => {
        pub async fn $fn_name(
            State(state): State<Arc<AppState>>,
            headers: HeaderMap,
            bytes: ApiBytes,
        ) -> axum::response::Response {
            passthrough(state, headers, bytes.0, $sub).await
        }
    };
}

json_passthrough_handler!(passthrough_embeddings, "embeddings");
json_passthrough_handler!(passthrough_rerank, "rerank");
json_passthrough_handler!(passthrough_moderations, "moderations");
json_passthrough_handler!(passthrough_images_generations, "images/generations");
json_passthrough_handler!(passthrough_images_edits, "images/edits");
json_passthrough_handler!(passthrough_images_upscale, "images/upscale");
json_passthrough_handler!(passthrough_videos, "videos");
// The Endpoints catalogue advertises these three; they were unrouted (404)
// while the generic single-provider passthrough machinery already existed.
// Dedicated provider semantics (e.g. search query translation) remain a
// parity candidate — see catchup/TS-PARITY.md.
json_passthrough_handler!(passthrough_videos_generations, "videos/generations");
json_passthrough_handler!(passthrough_music_generations, "music/generations");
json_passthrough_handler!(passthrough_search, "search");
json_passthrough_handler!(passthrough_batches_create, "batches");
json_passthrough_handler!(passthrough_speech_to_text_alias, "audio/transcriptions");

/// Raw passthrough (multipart / binary): forwards the client's body and
/// content-type verbatim — audio transcriptions/speech/translations, files.
async fn passthrough_raw(
    state: Arc<AppState>,
    headers: HeaderMap,
    bytes: Bytes,
    sub: &'static str,
    method: reqwest::Method,
) -> axum::response::Response {
    if let Err(e) = crate::server::auth::require(&state, &headers) {
        return e.into();
    }
    let (provider, model) = match resolve_passthrough_provider(&state, &headers, &bytes) {
        Ok(v) => v,
        Err(e) => return e.into(),
    };
    // Provider-only raw passthrough (audio/files): the allow-list verdict
    // judges the provider name — a restricted key must name it on the list.
    if let Some(entry) = crate::server::auth::model_access_entry(&state, &headers) {
        if !state.api_keys.admits_provider(&entry, &provider) {
            return crate::errors::ApiError::model_not_allowed(&entry.name, &provider).into();
        }
    }
    let ct = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    // `/audio/translations` is the one raw route that cannot relay the body
    // verbatim: the client sends a routing id (`openai/whisper-1`) but Whisper
    // only accepts the native name (`whisper-1`). Parity with
    // open-sse/handlers/audioTranslation.ts, which rebuilds the form with
    // `model: modelId` instead of forwarding the request through.
    let bytes = if sub == "audio/translations" {
        let Some(model) = model.as_deref() else {
            return crate::errors::ApiError::new(400, "model is required").into();
        };
        if !multipart_has_field(&bytes, "file") {
            return crate::errors::ApiError::new(400, "file is required").into();
        }
        let native = crate::model::parse_model(model).model;
        match rewrite_multipart_field(&bytes, "model", &native) {
            Some(rewritten) => Bytes::from(rewritten),
            // Framing we do not understand: relay unchanged rather than corrupt.
            None => bytes,
        }
    } else {
        bytes
    };
    forward_single_provider(state, provider, sub, bytes, ct, method).await
}

macro_rules! raw_passthrough_handler {
    ($fn_name:ident, $sub:literal) => {
        pub async fn $fn_name(
            State(state): State<Arc<AppState>>,
            headers: HeaderMap,
            bytes: ApiBytes,
        ) -> axum::response::Response {
            passthrough_raw(state, headers, bytes.0, $sub, reqwest::Method::POST).await
        }
    };
}

raw_passthrough_handler!(passthrough_audio_transcriptions, "audio/transcriptions");
raw_passthrough_handler!(passthrough_audio_translations, "audio/translations");
raw_passthrough_handler!(passthrough_audio_speech, "audio/speech");
raw_passthrough_handler!(passthrough_speech_to_text, "speech-to-text");
raw_passthrough_handler!(passthrough_text_to_speech, "text-to-speech");
raw_passthrough_handler!(passthrough_ocr, "ocr");
raw_passthrough_handler!(passthrough_files, "files");

/// `POST /v1/batches` (JSON) — alias of passthrough_batches_create.
pub async fn passthrough_batches(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: ApiBytes,
) -> axum::response::Response {
    passthrough(state, headers, bytes.0, "batches").await
}

/// `GET /v1/batches` / `GET /v1/batches/{id}` — provider list/get via the
/// `x-omniroute-provider` header (batches have no model field).
///
/// Both forward with the operator's real upstream credentials
/// (`auth_headers_for`) and return the upstream response verbatim, so both
/// must be authenticated exactly like the inference endpoints. Without the
/// check a caller with no key at all could read another account's batches:
/// `GET /v1/models` answered 401 while `GET /v1/batches` walked straight
/// through to the upstream.
pub async fn passthrough_batches_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> axum::response::Response {
    if let Err(e) = crate::server::auth::require(&state, &headers) {
        return e.into();
    }
    let provider = match headers
        .get("x-omniroute-provider")
        .and_then(|v| v.to_str().ok())
    {
        Some(p) => p.to_string(),
        None => {
            return ApiError::new(400, "batch listing requires an x-omniroute-provider header")
                .into_response()
        }
    };
    forward_single_provider(
        state,
        provider,
        "batches",
        Bytes::new(),
        None,
        reqwest::Method::GET,
    )
    .await
}

pub async fn passthrough_batches_get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(batch_id): axum::extract::Path<String>,
) -> axum::response::Response {
    if let Err(e) = crate::server::auth::require(&state, &headers) {
        return e.into();
    }
    let provider = match headers
        .get("x-omniroute-provider")
        .and_then(|v| v.to_str().ok())
    {
        Some(p) => p.to_string(),
        None => {
            return ApiError::new(400, "batch lookup requires an x-omniroute-provider header")
                .into_response()
        }
    };
    // The id is caller-controlled and is interpolated into the upstream path.
    // Percent-decode it so an id that arrives encoded (`batch_%2Fabc`) is
    // forwarded as the id it denotes, and reject one that still contains a
    // slash after decoding — that would address another resource.
    let decoded = percent_decode(&batch_id);
    if decoded.contains('/') {
        return ApiError::new(400, "batch id must not contain a path separator").into_response();
    }
    let sub = format!("batches/{decoded}");
    forward_single_provider_owned(
        state,
        provider,
        sub,
        Bytes::new(),
        None,
        reqwest::Method::GET,
    )
    .await
}

/// Percent-decode a path segment, leaving an invalid sequence as-is.
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = &value[i + 1..i + 3];
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn forward_single_provider_owned(
    state: Arc<AppState>,
    provider: String,
    sub: String,
    bytes: Bytes,
    _content_type: Option<String>,
    method: reqwest::Method,
) -> axum::response::Response {
    let Some(entry) = state.registry.get(&provider) else {
        return ApiError::new(404, format!("unknown provider '{provider}'")).into_response();
    };
    let Some(base) = state.base_url_for(&state.registry, &provider) else {
        return ApiError::new(
            500,
            format!("no upstream configured for provider '{provider}'"),
        )
        .into_response();
    };
    let url = format!(
        "{}/{}",
        base.trim_end_matches('/'),
        sub.trim_start_matches('/')
    );
    let headers_v = auth_headers_for(&state, &entry, &provider);
    let body = if bytes.is_empty() { None } else { Some(bytes) };

    // Passthrough must honour the same egress tiers as the chat path: an
    // operator who pinned a `proxy_url` on the provider's connection expects
    // this traffic to leave through that proxy too. There is no account
    // selection on this route, so the first connection for the provider owns
    // the exit; with no such connection the pool may still assign one.
    let passthrough_conn = state
        .provider_connections
        .list(false)
        .into_iter()
        .find(|c| c.provider == provider);
    let pinned_proxy = passthrough_conn
        .as_ref()
        .and_then(|c| c.proxy_url.as_deref())
        .map(str::to_string);
    let conn_id = passthrough_conn
        .as_ref()
        .map(|c| c.id.clone())
        .unwrap_or_default();

    let (exit, headers_v) = match state.exit_for_egress(
        &provider,
        &conn_id,
        pinned_proxy.as_deref(),
        &url,
        None,
        headers_v,
    ) {
        Ok(v) => v,
        // Fail closed, exactly like the chat path: a pinned proxy that cannot
        // be dialled must not silently fall back to this host's real IP.
        Err(e) => return e.into_response(),
    };

    match state
        .upstream
        .execute_via(
            exit,
            &url,
            method,
            headers_v,
            body,
            state.config.request_timeout_ms,
        )
        .await
    {
        Ok(r) => {
            let status = r.status();
            let ct = r
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_string();
            axum::http::Response::builder()
                .status(status)
                .header("content-type", ct)
                .body(axum::body::Body::from_stream(r.bytes_stream()))
                .unwrap()
        }
        Err(e) => ApiError::new(502, format!("network error: {e}")).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::{multipart_has_field, rewrite_multipart_field};

    /// A realistic Whisper translation form: routing id + file part.
    fn form(model: &str) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"--X\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n");
        b.extend_from_slice(model.as_bytes());
        b.extend_from_slice(
            b"\r\n--X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\
              Content-Type: audio/mpeg\r\n\r\n\x00\x01\x02\r\n--X--\r\n",
        );
        b
    }

    #[test]
    fn rewrites_routing_id_to_native_model() {
        let out = rewrite_multipart_field(&form("openai/whisper-1"), "model", "whisper-1")
            .expect("field present");
        let s = String::from_utf8_lossy(&out);
        assert!(s.contains("name=\"model\"\r\n\r\nwhisper-1\r\n"), "{s}");
        assert!(!s.contains("openai/whisper-1"), "{s}");
    }

    #[test]
    fn leaves_file_part_byte_identical() {
        let original = form("openai/whisper-1");
        let out = rewrite_multipart_field(&original, "model", "whisper-1").unwrap();
        // The audio payload and its terminator must survive untouched.
        assert!(out.windows(12).any(|w| w == b"\x00\x01\x02\r\n--X--\r\n"));
        assert_eq!(
            original.len() - "openai/whisper-1".len() + "whisper-1".len(),
            out.len()
        );
    }

    #[test]
    fn absent_field_returns_none() {
        assert!(rewrite_multipart_field(b"--X\r\n\r\nhi\r\n--X--\r\n", "model", "x").is_none());
        assert!(rewrite_multipart_field(&form("whisper-1"), "prompt", "x").is_none());
    }

    #[test]
    fn malformed_framing_does_not_corrupt() {
        // A part header with no CRLF-CRLF separator: rewriting must bail out.
        let body = b"--X\r\nContent-Disposition: form-data; name=\"model\"";
        assert!(rewrite_multipart_field(body, "model", "whisper-1").is_none());
    }

    #[test]
    fn detects_required_parts() {
        let body = form("openai/whisper-1");
        assert!(multipart_has_field(&body, "model"));
        assert!(multipart_has_field(&body, "file"));
        assert!(!multipart_has_field(&body, "language"));
        assert!(!multipart_has_field(b"--X--\r\n", "file"));
    }
}
