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
    crate::server::body::parse_json_body(bytes)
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

/// Accounting context for one passthrough/search dispatch: what the
/// request log/history/stats record and what the quota tracker charges.
/// Passthrough used to bypass all three, so embeddings/search traffic was
/// invisible and unmetered while chat on the same account was not.
#[derive(Clone)]
struct PassthroughCtx {
    /// Model string the client asked for (or `provider/<surface>`).
    model: String,
    routed_model: Option<String>,
    endpoint: String,
    requester: Option<String>,
    /// Dashboard API-key id that admitted the request (`None` = master key
    /// or operator session). Passed to `log_request` for spend attribution and
    /// `noLog`, exactly like the chat funnel (#127).
    api_key_id: Option<String>,
    /// Estimated prompt tokens reserved at admission and settled when the
    /// upstream reports no usage (0 for binary/multipart bodies).
    est_tokens: u64,
    started: std::time::Instant,
    /// Inbound headers forwarded upstream (idempotency, org, accept):
    /// dropping `Idempotency-Key` made safe client retries unsafe.
    forward_headers: Vec<(String, String)>,
}

impl PassthroughCtx {
    fn new(
        state: &Arc<AppState>,
        headers: &HeaderMap,
        model: String,
        routed_model: Option<String>,
        sub: &str,
        est_tokens: u64,
    ) -> Self {
        Self {
            model,
            routed_model,
            endpoint: format!("/v1/{sub}"),
            requester: crate::server::auth::inference_requester(state, headers),
            api_key_id: crate::server::auth::inference_api_key_id(state, headers),
            est_tokens,
            started: std::time::Instant::now(),
            forward_headers: [
                "idempotency-key",
                "openai-organization",
                "openai-project",
                "openai-beta",
                "anthropic-beta",
                "range",
                "if-range",
                "accept",
            ]
            .iter()
            .filter_map(|name| {
                headers
                    .get(*name)
                    .and_then(|v| v.to_str().ok())
                    .map(|v| (name.to_string(), v.to_string()))
            })
            .collect(),
        }
    }

    fn log(
        &self,
        state: &AppState,
        provider: Option<&str>,
        account: Option<String>,
        status: u16,
        usage: crate::state::TokenUsage,
    ) {
        // Spend attribution and `noLog` are handled inside `log_request`
        // from `api_key_id`; passthrough must not bypass either.
        state.log_request(crate::state::RequestLogEntry {
            id: String::new(),
            ts_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0),
            model: self.model.clone(),
            combo: None,
            combo_known: true,
            routed_model: self.routed_model.clone(),
            provider: provider.map(str::to_string),
            account,
            requester: self.requester.clone(),
            api_key_id: self.api_key_id.clone(),
            endpoint: self.endpoint.clone(),
            reasoning_effort: None,
            client_ip: None,
            status,
            latency_ms: self.started.elapsed().as_millis() as u64,
            tokens_saved: 0,
            compressed: false,
            prompt_tokens: usage.prompt,
            completion_tokens: usage.completion,
            cache_read_tokens: usage.cache_read,
            cache_write_tokens: usage.cache_write,
            reasoning_tokens: usage.reasoning,
            neurons: usage.neurons,
            stream: false,
            selection_reason: None,
            is_fallback: None,
            request_id: String::new(),
        });
    }
}

/// Estimated prompt tokens for a JSON passthrough body (bytes/4, capped so
/// a base64 image payload does not reserve a whole token window).
fn est_json_tokens(bytes: &[u8]) -> u64 {
    ((bytes.len() as u64) / 4).min(200_000)
}

/// Admit one passthrough/search dispatch against the same quota tracker
/// chat uses. `quota_key` is the paired connection id, or the provider id
/// for the config/env credential — the same keys chat charges.
fn admit_passthrough(
    state: &AppState,
    provider: &str,
    quota_key: &str,
    est_tokens: u64,
) -> Result<std::sync::Arc<crate::router::quota::Permit>, (u64, &'static str, bool)> {
    // Third field: true quota exhaustion (reserve unlock). Busy
    // (in-flight cap) is saturation, not exhaustion — search
    // unlocking its quota-only reserve on Busy diverged from
    // dispatch, where Busy never sets quota_seen.
    use crate::router::quota::Verdict;
    match state.quota.try_acquire_with_token_reserve(
        provider,
        quota_key,
        crate::router::quota::now_ms(),
        // Passthrough estimate is prompt-side only; no declared output.
        crate::router::quota::TokenReserve::declared(est_tokens, 0),
    ) {
        Ok(permit) => Ok(permit),
        Err(Verdict::Exhausted { retry_after_ms, limit }) => {
            Err((retry_after_ms, limit, true))
        }
        Err(Verdict::Busy { retry_after_ms }) => Err((retry_after_ms, "in-flight", false)),
        Err(Verdict::Allowed) => Err((0, "quota", false)),
    }
}

fn quota_denied_response(
    retry_after_ms: u64,
    limit: &str,
    earliest_wait_ms: u64,
) -> axum::response::Response {
    // A 0/unknown wait still carries Retry-After, floored to a
    // beat: headerless 429s make clients retry blindly.
    let retry_after_ms = retry_after_ms.max(1_000);
    let earliest_wait_ms = earliest_wait_ms.max(1_000).min(retry_after_ms);
    let sooner = if earliest_wait_ms < retry_after_ms {
        format!("; earliest lane frees in {earliest_wait_ms}ms")
    } else {
        String::new()
    };
    // In-flight saturation is not quota exhaustion; name it so.
    let (message, code) = if limit == "in-flight" {
        (
            format!("provider busy (in-flight cap, retry in {retry_after_ms}ms{sooner})"),
            "provider_busy",
        )
    } else if sooner.is_empty() {
        (
            format!("quota exhausted ({limit} limit, earliest reset in {retry_after_ms}ms)"),
            "quota_exhausted",
        )
    } else {
        (
            format!("quota exhausted ({limit} limit, reset in {retry_after_ms}ms{sooner})"),
            "quota_exhausted",
        )
    };
    let mut err = ApiError::new(429, message);
    err.code = code.to_string();
    err.etype = "rate_limit_error".to_string();
    let mut resp: axum::response::Response = err.into();
    let secs = earliest_wait_ms.div_ceil(1000).max(1);
    if let Ok(hv) = axum::http::HeaderValue::from_str(&secs.to_string()) {
        resp.headers_mut().insert(axum::http::header::RETRY_AFTER, hv);
    }
    resp
}

/// Retry-After to forward on a passthrough response: a 429
/// always carries one, floored to a beat when upstream sent
/// none or `0`; other statuses keep the upstream value.
fn passthrough_retry_after(status: u16, upstream: Option<std::time::Duration>) -> Option<String> {
    if status == 429 {
        let secs = upstream
            .map(|d| (d.as_millis() as u64).div_ceil(1000))
            .unwrap_or(1)
            .max(1);
        Some(secs.to_string())
    } else {
        upstream.map(|d| (d.as_millis() as u64).div_ceil(1000).max(1).to_string())
    }
}

/// BLOCK7/8: a quota verdict already answered by sibling A in
/// a passthrough replay chain — 429, 402, or a quota-classified
/// 403. B's pre-dispatch terminal reason (admission
/// exhausted/saturated, no credential/base, OAuth or egress
/// local failure) must not discard it: the terminal answer
/// keeps A's status as `quota_exhausted` carrying the earliest
/// known Retry-After. A dispatched B verdict (200/500/…) still
/// stands — this only outranks local refusals.
#[derive(Clone)]
struct PriorQuota {
    provider: String,
    status: u16,
    retry_after_ms: Option<u64>,
}

/// Whether a passthrough sibling verdict is a quota verdict
/// worth carrying: 429 and 402 by status, 403 only when its
/// body carries a terminal-quota code/phrase (a bare 403 is a
/// permission refusal, never quota).
fn passthrough_quota_verdict(status: u16, body_text: &str) -> bool {
    match status {
        429 | 402 => true,
        403 => {
            let body_json = serde_json::from_str::<Value>(body_text).ok();
            let error = crate::upstream::executor::upstream_error_with_text(
                status,
                body_json,
                Some(body_text),
            );
            crate::errors::has_terminal_quota_text(&error.message)
                || crate::errors::has_terminal_quota_code(&error.code, &error.etype)
                || crate::errors::has_terminal_quota_text(body_text)
        }
        _ => false,
    }
}

fn merge_prior_quota(
    prior: Option<PriorQuota>,
    provider: &str,
    status: u16,
    retry_after: Option<std::time::Duration>,
) -> PriorQuota {
    let retry_after_ms = retry_after
        .map(|d| d.as_millis() as u64)
        .filter(|ms| *ms > 0);
    match prior {
        Some(mut prior) => {
            prior.retry_after_ms = match (prior.retry_after_ms, retry_after_ms) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (known, None) => known,
                (None, known) => known,
            };
            prior
        }
        None => PriorQuota {
            provider: provider.to_string(),
            status,
            retry_after_ms,
        },
    }
}

fn prior_quota_response(
    prior: &PriorQuota,
    sooner_ms: Option<u64>,
) -> axum::response::Response {
    let wait_ms = [prior.retry_after_ms, sooner_ms]
        .into_iter()
        .flatten()
        .filter(|ms| *ms > 0)
        .min()
        .unwrap_or(1_000);
    let mut error = ApiError::new(
        prior.status,
        format!(
            "quota exhausted: provider '{}' returned {}",
            prior.provider, prior.status
        ),
    );
    error.code = "quota_exhausted".to_string();
    error.etype = if prior.status == 429 {
        "rate_limit_error".to_string()
    } else {
        "insufficient_quota".to_string()
    };
    error.rate_limit = Some(crate::router::ratelimit::RateLimitSignal {
        retry_after_ms: Some(wait_ms),
        source: "retry-after".to_string(),
        ..Default::default()
    });
    error.into_response()
}

/// The provider-native id for `model` when it is a routing id addressed
/// to `provider` (`provider/model`, prefix aliases included). `None`
/// when the prefix names a different provider or the string resolved
/// through the bare-model alias table: with the provider pinned by
/// header, a body model like `openai/gpt-4o` sent to an OpenRouter-style
/// upstream is that upstream's *native* slash id and must be forwarded
/// verbatim, not stripped to `gpt-4o`.
fn native_model_for(
    parsed: &crate::model::ParsedModel,
    provider: &str,
) -> Option<String> {
    if parsed.is_alias || parsed.provider.as_deref() != Some(provider) {
        return None;
    }
    Some(parsed.model.clone())
}

/// Rewrite a JSON body's `model` from the routing id for `provider` to
/// the provider-native id, exactly like the chat funnel. Returns the
/// rewritten bytes, the original model string and the native id; `None`
/// when the body is not JSON or its model is not a routing id for this
/// provider (see [`native_model_for`]).
fn rewrite_json_model(
    state: &AppState,
    bytes: &[u8],
    provider: &str,
) -> Option<(Bytes, String, String)> {
    let mut body: Value = serde_json::from_slice(bytes).ok()?;
    let model = body.get("model")?.as_str()?.trim().to_string();
    let native = native_model_for(&state.parse_model(&model), provider)?;
    if native == model {
        return None;
    }
    body["model"] = Value::String(native.clone());
    Some((Bytes::from(body.to_string()), model, native))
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
    if let Err(e) = crate::server::body::require_json_content_type(&headers) {
        return e.into();
    }
    let mut body = match parse_body(&bytes) {
        Ok(b) => b,
        Err(e) => return e.into(),
    };
    let model = match extract_model(&body) {
        Ok(m) => m,
        Err(e) => return e.into(),
    };
    // CRLF/control in a model/provider name is log/header injection
    // material and never a real model id.
    if model.len() > 512 || model.chars().any(|c| c.is_control()) {
        return crate::errors::ApiError::new(400, "model name is invalid").into();
    }
    // Secret redaction: mask before compression/translation/dispatch so
    // only labels ever reach the provider, logs or cache-affinity hashing.
    let (body, redaction) = crate::server::secret_redaction::mask_request_off_worker(
        state.clone(),
        headers.clone(),
        body,
        true,
        bytes.len(),
    )
    .await;
    let redaction = match redaction {
        Ok(outcome) => outcome,
        Err(e) => return e.into(),
    };
    let stream = stream_flag(&body);
    let compression_header = headers
        .get("x-omniroute-compression")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let req = ChatRequest {
        inbound_format: inbound,
        api_key: crate::server::auth::inference_key_of(&headers),
        body,
        model_str: model,
        stream,
        endpoint: endpoint.to_string(),
        client_ip: crate::core::chat_core::client_ip_from_headers(&headers, remote),
        reasoning_effort: None,
        requester: crate::server::auth::inference_requester(&state, &headers),
        api_key_id: crate::server::auth::inference_api_key_id(&state, &headers),
        compression_header,
        compression_pipeline_ran: false,
        body_tokens: 0,
        session_id: crate::core::chat_core::session_id_from_headers(&headers),
        require_parameters: false,
        forward_headers: crate::core::chat_core::protocol_headers_from(&headers),
    };
    let response = handle_chat(state, req).await;
    match redaction {
        Some(outcome) => crate::server::secret_redaction::restore_response(response, outcome),
        None => response,
    }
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
        let parsed = state.parse_model(p);
        return Ok((
            parsed.provider.unwrap_or_else(|| state.resolve_provider_token(p)),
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
        if let Some(m) = extract_multipart_model(bytes, Some(ct)) {
            let parsed = parse_model_with_registry(state, &m);
            if let Some(provider) = parsed.provider {
                return Ok((provider, Some(m)));
            }
        }
        return Err(ApiError::new(400, "multipart requests need a model form field like 'provider/model' or an x-omniroute-provider header"));
    }
    Err(ApiError::new(400, "passthrough endpoints require a 'provider/model' model string or an x-omniroute-provider header"))
}

/// One parsed multipart part: byte ranges into the original body.
struct MultipartPart {
    name: String,
    is_file: bool,
    value_start: usize,
    value_end: usize,
}

/// Parse multipart framing by boundary. The old crude scan searched
/// for `name="model"` anywhere in the body, so file *content*
/// containing that marker hijacked routing, and the rewrite could
/// splice into file bytes. Here only real part headers count, file
/// parts are never treated as fields, and every byte outside the
/// rewritten value is preserved exactly.
///
/// Dialects accepted: CRLF or LF line endings, preamble before the
/// first delimiter, quoted or unquoted disposition parameters in any
/// order (`filename=` before `name=` included).
fn parse_multipart_parts(body: &[u8], boundary: &str) -> Vec<MultipartPart> {
    let delim = format!("--{boundary}");
    let delim = delim.as_bytes();
    let mut parts = Vec::new();
    let mut pos = 0usize;
    // A delimiter only counts at a line start (body start or after LF)
    // and when followed by `--`, transport padding, or a line ending.
    let find_delim = |from: usize| -> Option<usize> {
        let mut at = from;
        while let Some(rel) = find_subslice(&body[at..], delim) {
            let idx = at + rel;
            let after = idx + delim.len();
            let line_start = idx == 0 || body[idx - 1] == b'\n';
            let tail_ok = body[after..].starts_with(b"--")
                || body[after..].starts_with(b"\r\n")
                || body[after..].starts_with(b"\n")
                || body[after..].starts_with(b" ")
                || body[after..].starts_with(b"\t")
                || after == body.len();
            if line_start && tail_ok {
                return Some(idx);
            }
            at = idx + 1;
        }
        None
    };
    while let Some(idx) = find_delim(pos) {
        let mut after = idx + delim.len();
        if body[after..].starts_with(b"--") {
            break;
        }
        while body.get(after).is_some_and(|b| *b == b' ' || *b == b'\t') {
            after += 1;
        }
        let header_start = if body[after..].starts_with(b"\r\n") {
            after + 2
        } else if body[after..].starts_with(b"\n") {
            after + 1
        } else {
            pos = after;
            continue;
        };
        // Header block ends at a blank line, CRLF or LF dialect.
        let crlf = find_subslice(&body[header_start..], b"\r\n\r\n")
            .map(|r| (header_start + r, 4));
        let lf = find_subslice(&body[header_start..], b"\n\n")
            .map(|r| (header_start + r, 2));
        let Some((sep_at, sep_len)) = [crlf, lf]
            .into_iter()
            .flatten()
            .min_by_key(|(at, _)| *at)
        else {
            break;
        };
        let headers = String::from_utf8_lossy(&body[header_start..sep_at]).into_owned();
        let value_start = sep_at + sep_len;
        // Value runs to the line ending before the next delimiter.
        let Some(next) = find_delim(value_start) else {
            break;
        };
        let mut value_end = next;
        if value_end > value_start && body[value_end - 1] == b'\n' {
            value_end -= 1;
            if value_end > value_start && body[value_end - 1] == b'\r' {
                value_end -= 1;
            }
        }
        if let Some(name) = disposition_param(&headers, "name") {
            parts.push(MultipartPart {
                is_file: disposition_param(&headers, "filename")
                    .is_some_and(|f| !f.is_empty()),
                name,
                value_start,
                value_end,
            });
        }
        pos = next;
    }
    parts
}

/// One Content-Disposition parameter by exact key. Splitting on `;`
/// (quote-aware) and matching the whole key is what keeps
/// `filename="x"` from answering a lookup for `name`, and unquoted
/// tokens (`name=model`) parse the same as quoted ones.
fn disposition_param(headers: &str, key: &str) -> Option<String> {
    for line in headers.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("content-disposition") {
            continue;
        }
        let mut quoted = false;
        let mut start = 0usize;
        let bytes = value.as_bytes();
        let mut segments: Vec<&str> = Vec::new();
        for (i, b) in bytes.iter().enumerate() {
            match b {
                b'"' => quoted = !quoted,
                b';' if !quoted => {
                    segments.push(&value[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
        segments.push(&value[start..]);
        for segment in segments {
            let Some((k, v)) = segment.split_once('=') else {
                continue;
            };
            if k.trim().eq_ignore_ascii_case(key) {
                let v = v.trim();
                let v = v
                    .strip_prefix('"')
                    .and_then(|rest| rest.strip_suffix('"'))
                    .unwrap_or(v);
                return Some(v.to_string());
            }
        }
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    // First-byte anchored scan: the naive windows() comparison made a
    // crafted near-boundary 32MiB body a CPU lever.
    let first = needle[0];
    let mut at = 0usize;
    while at + needle.len() <= haystack.len() {
        let rel = haystack[at..].iter().position(|b| *b == first)?;
        let idx = at + rel;
        if idx + needle.len() > haystack.len() {
            return None;
        }
        if &haystack[idx..idx + needle.len()] == needle {
            return Some(idx);
        }
        at = idx + 1;
    }
    None
}

/// Boundary from the Content-Type header, else inferred from the
/// first delimiter-looking line (preamble tolerated).
fn multipart_boundary(body: &[u8], content_type: Option<&str>) -> Option<String> {
    if let Some(ct) = content_type {
        for param in ct.split(';') {
            let param = param.trim();
            if let Some(v) = param
                .strip_prefix("boundary=")
                .or_else(|| param.strip_prefix("Boundary="))
            {
                let v = v.trim().trim_matches('"');
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    for line in body.split(|b| *b == b'\n') {
        let line = std::str::from_utf8(line).ok()?.trim_end_matches('\r');
        if let Some(b) = line.strip_prefix("--").filter(|b| !b.is_empty()) {
            return Some(b.trim_end_matches("--").to_string());
        }
    }
    None
}

fn multipart_parts(body: &[u8], content_type: Option<&str>) -> Vec<MultipartPart> {
    match multipart_boundary(body, content_type) {
        Some(boundary) => parse_multipart_parts(body, &boundary),
        None => Vec::new(),
    }
}

fn extract_multipart_model(body: &[u8], content_type: Option<&str>) -> Option<String> {
    extract_multipart_field(body, content_type, "model")
}

fn extract_multipart_field(body: &[u8], content_type: Option<&str>, field: &str) -> Option<String> {
    let parts = multipart_parts(body, content_type);
    let part = parts.iter().find(|p| p.name == field && !p.is_file)?;
    let value = String::from_utf8_lossy(&body[part.value_start..part.value_end])
        .trim()
        .to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

/// Replace the value of one non-file multipart field, leaving every
/// other byte (file parts, boundaries, headers) untouched.
fn rewrite_multipart_field(
    body: &[u8],
    content_type: Option<&str>,
    field: &str,
    new_value: &str,
) -> Option<Vec<u8>> {
    let parts = multipart_parts(body, content_type);
    let part = parts.iter().find(|p| p.name == field && !p.is_file)?;
    let mut out = Vec::with_capacity(body.len() + new_value.len());
    out.extend_from_slice(&body[..part.value_start]);
    out.extend_from_slice(new_value.as_bytes());
    out.extend_from_slice(&body[part.value_end..]);
    Some(out)
}

/// Mask secret-shaped text in multipart non-file fields (prompt,
/// input, instructions, …) in place, byte-preserving elsewhere:
/// file parts, boundaries, and headers are untouched. Routing fields
/// (`model`, `purpose`) are excluded — masking a model id would
/// break dispatch, and they are judged by scope checks already.
/// Returns the (possibly rewritten) body and the redaction outcome
/// for output masking/restore; block mode refuses here too.
#[allow(clippy::result_large_err)]
fn mask_multipart_text_fields(
    state: &AppState,
    headers: &HeaderMap,
    bytes: &Bytes,
    content_type: Option<&str>,
) -> Result<(Bytes, Option<crate::server::secret_redaction::MaskOutcome>), ApiError> {
    let parts: Vec<MultipartPart> = multipart_parts(bytes, content_type)
        .into_iter()
        .filter(|part| {
            !part.is_file && !matches!(part.name.as_str(), "model" | "purpose")
        })
        .collect();
    if parts.is_empty() {
        let outcome = crate::server::secret_redaction::output_mask_outcome(state, headers)?;
        return Ok((bytes.clone(), outcome));
    }
    // One object per field keeps the field-name context (a field
    // named `api_key` masks its plain value) and duplicate names.
    let mut body = Value::Array(
        parts
            .iter()
            .map(|part| {
                let value =
                    String::from_utf8_lossy(&bytes[part.value_start..part.value_end])
                        .into_owned();
                let mut object = serde_json::Map::new();
                object.insert(part.name.clone(), Value::String(value));
                Value::Object(object)
            })
            .collect(),
    );
    let outcome =
        crate::server::secret_redaction::mask_request(state, headers, &mut body, false)?;
    let Some(outcome) = outcome else {
        return Ok((bytes.clone(), None));
    };
    if !outcome.request_masked {
        return Ok((bytes.clone(), Some(outcome)));
    }
    let masked: Vec<String> = body
        .as_array()
        .map(|rows| {
            rows.iter()
                .zip(parts.iter())
                .map(|(row, part)| {
                    row.get(&part.name)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string()
                })
                .collect()
        })
        .unwrap_or_default();
    let mut out = bytes.to_vec();
    // Rewrite back-to-front so earlier byte ranges stay valid.
    for (part, value) in parts.iter().zip(masked.iter()).rev() {
        out.splice(part.value_start..part.value_end, value.bytes());
    }
    Ok((Bytes::from(out), Some(outcome)))
}

/// Whether a multipart body carries a part with this field name.
#[cfg(test)]
fn multipart_has_field(body: &[u8], content_type: Option<&str>, field: &str) -> bool {
    multipart_parts(body, content_type)
        .iter()
        .any(|p| p.name == field)
}

/// How many non-file parts carry this field name. Duplicate `model`
/// fields are rejected by callers: the gateway routed/scoped on the
/// first while most upstream form parsers execute on the last.
fn multipart_field_count(body: &[u8], content_type: Option<&str>, field: &str) -> usize {
    multipart_parts(body, content_type)
        .iter()
        .filter(|p| p.name == field && !p.is_file)
        .count()
}

/// Whether the named part exists with a non-empty value.
fn multipart_part_nonempty(body: &[u8], content_type: Option<&str>, field: &str) -> bool {
    multipart_parts(body, content_type)
        .iter()
        .any(|p| p.name == field && p.value_end > p.value_start)
}

/// Join an aux sub-path onto a provider base URL. Most registry bases
/// end in `/chat/completions` (the chat path); blindly appending
/// produced `.../chat/completions/rerank` for 109/158 providers.
/// Strip a trailing chat/messages/responses path, and never duplicate
/// the sub-path when the base already ends with it.
fn aux_url(base: &str, sub: &str) -> String {
    let (base_path, base_query) = match base.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (base, None),
    };
    let (sub_path, sub_query) = match sub.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (sub, None),
    };
    let root = crate::upstream::executor::api_root(base_path);
    let sub_path = sub_path.trim_start_matches('/');
    let joined = if root.ends_with(&format!("/{sub_path}")) {
        root
    } else {
        format!("{root}/{sub_path}")
    };
    let query = [base_query, sub_query]
        .into_iter()
        .flatten()
        .filter(|q| !q.is_empty())
        .collect::<Vec<_>>()
        .join("&");
    if query.is_empty() {
        joined
    } else {
        format!("{joined}?{query}")
    }
}

fn auth_headers_for(
    entry: &RegistryEntry,
    api_key: Option<&str>,
) -> Vec<(String, String)> {
    let mut req_headers: Vec<(String, String)> =
        vec![("content-type".into(), "application/json".into())];
    // The paired connection's credential (see forward_single_provider_owned).
    // `AuthHeader::None` still sends nothing, and a blank key never becomes
    // an empty Bearer.
    crate::upstream::executor::push_auth_header(&mut req_headers, entry.auth_header, api_key);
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
    ctx: PassthroughCtx,
) -> axum::response::Response {
    // One dispatch path: passthrough leaves through the same egress
    // resolution as chat (`exit_for_egress` -> `execute_via`), never
    // around a pinned proxy / assignment / chain.
    forward_single_provider_owned(state, provider, sub.to_string(), bytes, content_type, method, ctx)
        .await
}

/// Parse against the live prefix registry (custom prefixes, catalogue
/// defaults, static aliases, dynamic registry ids) — see
/// [`AppState::parse_model`].
fn parse_model_with_registry(state: &AppState, model: &str) -> crate::model::ParsedModel {
    state.parse_model(model)
}

/// Exact-model scope verdict for passthrough surfaces. A restricted key
/// naming one model of a provider must not use every model/surface of
/// that provider: when the request names a model, judge that model;
/// provider-wide access needs an explicit `provider/*` allow entry.
fn scope_allows(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    provider: &str,
    model: Option<&str>,
) -> bool {
    let Some(entry) = crate::server::auth::model_access_entry(state, headers) else {
        return true;
    };
    // Provider access is a hard gate before any model logic: a bare
    // allowed model must not admit an excluded provider.
    if !entry.provider_access_allows(provider) {
        return false;
    }
    if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty() && *m != provider) {
        let parsed = state.parse_model(model);
        let native = if parsed.provider.as_deref() == Some(provider) {
            parsed.model.clone()
        } else {
            model.to_string()
        };
        // Identity choke: judge provider + remainder as one unit.
        // A bare-model second call re-parsed a slash model id's
        // namespace as a provider and widened the key.
        return state.api_keys.admits_candidate(&entry, provider, &native);
    }
    state.api_keys.admits_provider(&entry, provider)
}

/// Search-surface scope verdict for one named provider: every
/// sibling route that can reach search (header-named, body-named,
/// legacy passthrough) judges `admits_search_candidate`, never the
/// generic model verdict — a bare `search` (or bare native-model)
/// allow entry remainder-matched `{provider}/search` there and
/// admitted every search provider. Deny-whole over the matched
/// candidates' identity spellings, exactly like
/// `admit_search_candidates`; with no configured candidate the
/// named provider itself is judged (keyless dispatch).
fn search_provider_scope_allows(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    provider: &str,
) -> bool {
    let Some(entry) = crate::server::auth::model_access_entry(state, headers) else {
        return true;
    };
    let matched: Vec<SearchCandidate> = search_candidates(state)
        .into_iter()
        .filter(|c| search_candidate_matches_provider(c, provider))
        .collect();
    if matched.is_empty() {
        return state.api_keys.admits_search_candidate(&entry, provider);
    }
    matched.iter().all(|c| {
        search_candidate_identity_ids(c)
            .iter()
            .any(|id| state.api_keys.admits_search_candidate(&entry, id))
    })
}

/// Default provider for stock model-less shapes (moderations
/// without a model, files, batches): the configured `openai`
/// provider when usable, else the sole eligible provider, else
/// None (caller 400s naming the header — ambiguity is never
/// guessed). Eligible = usable credential, OpenAI/Responses wire
/// (Claude too for batches, which Anthropic also serves), not the
/// free lane, and inside the caller's key scope.
fn default_passthrough_provider(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    sub: &str,
) -> Option<String> {
    let eligible: Vec<String> = state
        .providers_with_keys()
        .into_iter()
        .filter(|provider| {
            !crate::opencode_free::is_free_lane_provider(provider)
                && state.registry.get(provider).is_some_and(|entry| {
                    matches!(
                        entry.format,
                        crate::registry::ProviderFormat::OpenAI
                            | crate::registry::ProviderFormat::OpenAIResponses
                    ) || (sub.starts_with("batches")
                        && entry.format == crate::registry::ProviderFormat::Claude)
                })
                && scope_allows(state, headers, provider, None)
        })
        .collect();
    if eligible.iter().any(|p| p == "openai") {
        return Some("openai".to_string());
    }
    match eligible.len() {
        1 => eligible.into_iter().next(),
        _ => None,
    }
}

/// Honest denial for a scope check: provider-scope when the key's
/// provider list excludes this provider, model-scope otherwise.
fn scope_denied_error(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    provider: &str,
    label: &str,
) -> crate::errors::ApiError {
    match crate::server::auth::model_access_entry(state, headers) {
        Some(entry) if !entry.provider_access_allows(provider) => {
            crate::errors::ApiError::provider_not_allowed(
                &entry.name,
                label,
                &entry.allowed_providers,
            )
        }
        Some(entry) => crate::errors::ApiError::model_not_allowed(&entry.name, label),
        None => crate::errors::ApiError::model_not_allowed("", label),
    }
}

/// OpenAI embeddings request -> Gemini embedContent/batchEmbedContents.
/// Returns (sub-path, body, native model, is_batch).
#[allow(clippy::result_large_err)]
fn gemini_embedding_transform(
    bytes: &[u8],
) -> Result<(String, Bytes, String, bool), ApiError> {
    let body: Value = serde_json::from_slice(bytes)
        .map_err(|_| ApiError::invalid_param("body", "embeddings body must be JSON"))?;
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .trim_start_matches("models/")
        .to_string();
    if model.is_empty() {
        return Err(ApiError::invalid_param("model", "model is required"));
    }
    if body
        .get("encoding_format")
        .and_then(Value::as_str)
        .is_some_and(|f| f != "float")
    {
        return Err(ApiError::unsupported_param("encoding_format", "Gemini"));
    }
    let texts: Vec<String> = match body.get("input") {
        Some(Value::String(t)) if !t.is_empty() => vec![t.clone()],
        Some(Value::Array(rows))
            if !rows.is_empty()
                && rows
                    .iter()
                    .all(|r| matches!(r, Value::String(t) if !t.is_empty())) =>
        {
            rows.iter()
                .filter_map(|r| r.as_str().map(str::to_string))
                .collect()
        }
        _ => {
            return Err(ApiError::invalid_param(
                "input",
                "Gemini embeddings input must be a string or array of strings",
            ))
        }
    };
    let dimensions = body.get("dimensions").and_then(Value::as_u64);
    let one = |text: &str| {
        let mut req = serde_json::json!({
            "model": format!("models/{model}"),
            "content": {"parts": [{"text": text}]},
        });
        if let Some(d) = dimensions {
            req["outputDimensionality"] = serde_json::json!(d);
        }
        req
    };
    let batch = texts.len() > 1;
    let (sub, payload) = if batch {
        (
            format!("models/{model}:batchEmbedContents"),
            serde_json::json!({"requests": texts.iter().map(|t| one(t)).collect::<Vec<_>>()}),
        )
    } else {
        (format!("models/{model}:embedContent"), one(&texts[0]))
    };
    Ok((sub, Bytes::from(payload.to_string()), model, batch))
}

/// Gemini embedding response -> OpenAI embeddings shape. Usage is
/// included only when Gemini reported it; never invented.
fn gemini_embedding_response(body: &Value, model: &str, batch: bool) -> Option<Value> {
    let vectors: Vec<Value> = if batch {
        body.get("embeddings")?
            .as_array()?
            .iter()
            .map(|e| e.get("values").cloned().unwrap_or(Value::Null))
            .collect()
    } else {
        vec![body.pointer("/embedding/values")?.clone()]
    };
    if vectors.iter().any(Value::is_null) {
        return None;
    }
    let data: Vec<Value> = vectors
        .into_iter()
        .enumerate()
        .map(|(index, embedding)| {
            serde_json::json!({"object": "embedding", "index": index, "embedding": embedding})
        })
        .collect();
    let mut out = serde_json::json!({
        "object": "list",
        "data": data,
        "model": model,
    });
    if let Some(total) = body
        .pointer("/usageMetadata/totalTokenCount")
        .and_then(Value::as_u64)
    {
        out["usage"] = serde_json::json!({"prompt_tokens": total, "total_tokens": total});
    }
    Some(out)
}


/// OpenAI embeddings response shape: `data[]` of numeric vectors (or
/// base64 strings when the client asked for that encoding). A chat
/// completion answering an embeddings call used to pass through as a
/// 200 embeddings response; shape is checked before delivery.
fn valid_embeddings_response(body: &Value) -> bool {
    let Some(data) = body.get("data").and_then(Value::as_array) else {
        return false;
    };
    !data.is_empty()
        && data.iter().all(|item| {
            let vector_ok = match item.get("embedding") {
                Some(Value::Array(values)) => {
                    !values.is_empty()
                        && values
                            .iter()
                            .all(|v| v.as_f64().is_some_and(f64::is_finite))
                }
                Some(Value::String(encoded)) => !encoded.trim().is_empty(),
                _ => false,
            };
            vector_ok
                && item
                    .get("index")
                    .is_none_or(|index| index.as_u64().is_some())
        })
}

/// Required-field validation for aux surfaces, naming the parameter.
/// Embeddings with no input used to embed "" with a 200.
fn validate_aux_body(sub: &str, body: &Value) -> Result<(), ApiError> {
    let need = |param: &str, ok: bool| -> Result<(), ApiError> {
        if ok {
            Ok(())
        } else {
            Err(ApiError::invalid_param(
                param,
                format!("{param} is required and must be valid for /v1/{sub}"),
            ))
        }
    };
    // Presence-only checks forwarded `input:123`, `documents:"string"`,
    // `top_n:-5` upstream to fail (or worse, succeed) there. Type-check
    // the fields this validator already names.
    let nonempty_str = |v: Option<&Value>| {
        matches!(v, Some(Value::String(s)) if !s.trim().is_empty())
    };
    let text_input = |v: Option<&Value>| match v {
        Some(Value::String(s)) => !s.is_empty(),
        // Embeddings also accept token arrays / arrays of token arrays.
        Some(Value::Array(a)) => {
            !a.is_empty()
                && a.iter().all(|item| match item {
                    Value::String(s) => !s.is_empty(),
                    Value::Number(_) => true,
                    Value::Array(inner) => {
                        !inner.is_empty() && inner.iter().all(Value::is_number)
                    }
                    _ => false,
                })
        }
        _ => false,
    };
    let positive_int = |v: Option<&Value>| match v {
        None => true,
        Some(Value::Number(n)) => n.as_i64().is_some_and(|i| i > 0),
        Some(_) => false,
    };
    match sub {
        "embeddings" => need("input", text_input(body.get("input"))),
        "rerank" => {
            need("query", nonempty_str(body.get("query")))?;
            need(
                "documents",
                matches!(body.get("documents"), Some(Value::Array(a)) if !a.is_empty()
                    && a.iter().all(|d| d.is_string() || d.is_object())),
            )?;
            need("top_n", positive_int(body.get("top_n")))
        }
        "moderations" => {
            // Stock multimodal shape: input is an array of
            // {type:"text",text} / {type:"image_url",image_url:{url}}
            // parts (omni-moderation). Text-only validation 400'd
            // every image moderation request.
            let multimodal = match body.get("input") {
                Some(Value::Array(parts)) => {
                    !parts.is_empty()
                        && parts.iter().all(|part| match part.get("type").and_then(Value::as_str) {
                            Some("text") => nonempty_str(part.get("text")),
                            Some("image_url") => {
                                nonempty_str(part.pointer("/image_url/url"))
                                    || nonempty_str(part.get("image_url"))
                            }
                            _ => false,
                        })
                }
                _ => false,
            };
            need("input", text_input(body.get("input")) || multimodal)
        }
        "images/generations" => {
            need("prompt", nonempty_str(body.get("prompt")))?;
            need("n", positive_int(body.get("n")))
        }
        "images/edits" | "images/variations" => {
            need("prompt", sub != "images/edits" || nonempty_str(body.get("prompt")))
        }
        "audio/speech" | "text-to-speech" => {
            need("input", nonempty_str(body.get("input")))?;
            need("voice", nonempty_str(body.get("voice")))
        }
        "batches" => {
            // Anthropic message batches carry requests[] inline; the
            // OpenAI shape carries input_file_id. Accepting only the
            // latter made Claude batches uncreatable through the
            // gateway even though the lane forwards them.
            if let Some(requests) = body.get("requests") {
                return need(
                    "requests",
                    matches!(requests, Value::Array(rows) if !rows.is_empty()
                        && rows.iter().all(|r| {
                            nonempty_str(r.get("custom_id"))
                                && r.get("params").is_some_and(Value::is_object)
                        })),
                );
            }
            need("input_file_id", nonempty_str(body.get("input_file_id")))?;
            need(
                "endpoint",
                matches!(
                    body.get("endpoint").and_then(Value::as_str),
                    Some(
                        "/v1/chat/completions"
                            | "/v1/completions"
                            | "/v1/embeddings"
                            | "/v1/responses"
                            | "/v1/moderations"
                    )
                ),
            )?;
            need(
                "completion_window",
                nonempty_str(body.get("completion_window")),
            )
        }
        _ => Ok(()),
    }
}

/// Built-in free-lane opt-in for aux passthrough surfaces: naming a
/// free-lane model here is egress to opencode.ai exactly like chat.
fn free_lane_passthrough_refusal(
    state: &AppState,
    provider: &str,
    model: Option<&str>,
) -> Option<ApiError> {
    if state.free_lane_enabled() || !crate::opencode_free::is_free_lane_provider(provider) {
        return None;
    }
    let native = model
        .map(|m| m.strip_prefix(&format!("{provider}/")).unwrap_or(m))
        .unwrap_or_default();
    if crate::opencode_free::decide(native, provider).allowed {
        Some(ApiError::free_lane_opt_in_required())
    } else {
        None
    }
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
    if let Some(e) = crate::server::auth::spend_limit_error(&state, &headers) {
        return e.into();
    }
    // provider resolution: header override first, then body
    if let Some(p) = headers
        .get("x-omniroute-provider")
        .and_then(|v| v.to_str().ok())
    {
        let parsed = state.parse_model(p);
        let provider = parsed.provider.unwrap_or_else(|| state.resolve_provider_token(p));
        // Provider-only passthrough: the whole provider is the target, so a
        // restricted key must name it on the allow list (`provider/…` counts).
        let inbound_ct = headers
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let is_multipart = inbound_ct
            .as_deref()
            .is_some_and(|c| c.starts_with("multipart/form-data"));
        if is_multipart && multipart_field_count(&bytes, inbound_ct.as_deref(), "model") > 1 {
            return ApiError::invalid_param(
                "model",
                "duplicate model form fields are not allowed",
            )
            .into();
        }
        let body_model = parse_body(&bytes)
            .ok()
            .and_then(|b| b.get("model").and_then(|m| m.as_str()).map(str::to_string))
            .or_else(|| extract_multipart_model(&bytes, inbound_ct.as_deref()));
        if let Some(e) =
            free_lane_passthrough_refusal(&state, &provider, body_model.as_deref())
        {
            return e.into();
        }
        // The search passthrough is a search surface whatever the
        // body model spelling; other subs keep the generic verdict.
        let scope_ok = if sub == "search" {
            search_provider_scope_allows(&state, &headers, &provider)
        } else {
            scope_allows(&state, &headers, &provider, body_model.as_deref())
        };
        if !scope_ok {
            return scope_denied_error(
                &state,
                &headers,
                &provider,
                body_model.as_deref().unwrap_or(&provider),
            )
            .into();
        }
        // Mask JSON content on this branch too; a non-JSON (multipart)
        // body is forwarded untouched — redaction is a JSON-content
        // feature and rewriting multipart framing would corrupt uploads.
        // Verbatim unless masking actually changed the body:
        // reserializing collapses duplicate keys and loses >2^53
        // integer precision on a feature that is off by default.
        let mut redaction = None;
        let bytes = match parse_body(&bytes) {
            Ok(body) => {
                if let Err(e) = validate_aux_body(sub, &body) {
                    return e.into();
                }
                let (body, outcome) =
                    crate::server::secret_redaction::mask_request_off_worker(
                        state.clone(),
                        headers.clone(),
                        body,
                        false,
                        bytes.len(),
                    )
                    .await;
                match outcome {
                    Ok(outcome) => {
                        let forwarded = if outcome.as_ref().is_some_and(|o| o.request_masked) {
                            Bytes::from(body.to_string())
                        } else {
                            bytes.clone()
                        };
                        redaction = outcome;
                        forwarded
                    }
                    Err(e) => return e.into(),
                }
            }
            Err(e) => {
                // Header-pinned garbage used to forward verbatim as
                // application/json. These are JSON surfaces; only a
                // multipart body may be non-JSON here. Multipart text
                // fields mask like JSON content, and the outcome
                // drives output masking on the response.
                if is_multipart {
                    match mask_multipart_text_fields(
                        &state,
                        &headers,
                        &bytes,
                        inbound_ct.as_deref(),
                    ) {
                        Ok((masked, outcome)) => {
                            redaction = outcome;
                            masked
                        }
                        Err(e) => return e.into(),
                    }
                } else {
                    return e.into();
                }
            }
        };
        // JSON bodies still carry the routing id in `model`; the upstream
        // only knows the native id (chat rewrites it the same way).
        let (bytes, model_label, routed) = match rewrite_json_model(&state, &bytes, &provider) {
            Some((rewritten, model, native)) => {
                (rewritten, model, Some(format!("{provider}/{native}")))
            }
            // routed_model must always be set or spend attribution
            // silently skips header-pinned aux traffic entirely.
            None => match &body_model {
                Some(model) => (
                    bytes,
                    model.clone(),
                    Some(format!("{provider}/{model}")),
                ),
                None => (
                    bytes,
                    format!("{provider}/{sub}"),
                    Some(format!("{provider}/{sub}")),
                ),
            },
        };
        let est = est_json_tokens(&bytes);
        let ctx = PassthroughCtx::new(&state, &headers, model_label, routed, sub, est);
        let response = forward_single_provider(
            state,
            provider,
            sub,
            bytes,
            if is_multipart { inbound_ct } else { None },
            reqwest::Method::POST,
            ctx,
        )
        .await;
        return match redaction {
            Some(outcome) => crate::server::secret_redaction::restore_response(response, outcome),
            None => response,
        };
    }
    let mut body = match parse_body(&bytes) {
        Ok(b) => b,
        Err(e) => return e.into(),
    };
    if let Err(e) = validate_aux_body(sub, &body) {
        return e.into();
    }
    // Moderations model is spec-optional and batches have no model
    // field: stock clients send neither model nor our provider
    // header. Route to the default provider (configured openai,
    // else sole eligible); only ambiguity 400s naming the header.
    if (sub == "moderations" || sub == "batches")
        && body.get("model").and_then(Value::as_str).is_none()
    {
        let Some(provider) = default_passthrough_provider(&state, &headers, sub) else {
            return ApiError::invalid_param(
                "x-omniroute-provider",
                format!(
                    "/v1/{sub} without a model needs an x-omniroute-provider header: no single default provider is configured"
                ),
            )
            .into();
        };
        if let Some(e) = free_lane_passthrough_refusal(&state, &provider, None) {
            return e.into();
        }
        let (body, redaction) = crate::server::secret_redaction::mask_request_off_worker(
            state.clone(),
            headers.clone(),
            body,
            false,
            bytes.len(),
        )
        .await;
        let redaction = match redaction {
            Ok(outcome) => outcome,
            Err(e) => return e.into(),
        };
        let bytes = Bytes::from(body.to_string());
        let est = est_json_tokens(&bytes);
        let ctx = PassthroughCtx::new(
            &state,
            &headers,
            format!("{provider}/{sub}"),
            Some(format!("{provider}/{sub}")),
            sub,
            est,
        );
        let response =
            forward_single_provider(state, provider, sub, bytes, None, reqwest::Method::POST, ctx)
                .await;
        return match redaction {
            Some(outcome) => crate::server::secret_redaction::restore_response(response, outcome),
            None => response,
        };
    }
    let model = match extract_model(&body) {
        Ok(m) => m,
        Err(e) => return e.into(),
    };
    let parsed = parse_model_with_registry(&state, &model);
    // Search-provider spelling (`TAVILY/search`, `tavily-search/…`)
    // resolves even when the registry token is case-mismatched.
    let (provider, parsed_model) = match parsed.provider {
        Some(provider) => (provider, parsed.model.clone()),
        None if sub == "search" => match model.split_once('/') {
            Some((head, rest))
                if !rest.is_empty()
                    && crate::search::SearchKind::for_provider(head).is_some() =>
            {
                (head.to_ascii_lowercase(), rest.to_string())
            }
            _ => {
                return ApiError::new(400, "passthrough endpoints require a 'provider/model' model string or an x-omniroute-provider header").into();
            }
        },
        None => {
            return ApiError::new(400, "passthrough endpoints require a 'provider/model' model string or an x-omniroute-provider header").into();
        }
    };
    let parsed = crate::model::ParsedModel {
        provider: Some(provider.clone()),
        model: parsed_model,
        extended_context: parsed.extended_context,
        is_alias: parsed.is_alias,
    };
    if let Some(e) = free_lane_passthrough_refusal(&state, &provider, Some(&parsed.model)) {
        return e.into();
    }
    if sub == "search" {
        if !search_provider_scope_allows(&state, &headers, &provider) {
            return scope_denied_error(&state, &headers, &provider, &model).into();
        }
    } else if let Some(entry) = crate::server::auth::model_access_entry(&state, &headers) {
        // Same allow-list verdict as the chat funnel, judged on the
        // full `provider/model` id the dispatch will use.
        if !state
            .api_keys
            .admits_model(&entry, &format!("{provider}/{}", parsed.model), false)
        {
            return scope_denied_error(&state, &headers, &provider, &model).into();
        }
    }
    let (mut body, redaction) = crate::server::secret_redaction::mask_request_off_worker(
        state.clone(),
        headers.clone(),
        body,
        false,
        bytes.len(),
    )
    .await;
    let redaction = match redaction {
        Ok(outcome) => outcome,
        Err(e) => return e.into(),
    };
    // Forward the provider-native model id, not the `provider/model`
    // routing id the client addressed us with. (This rewrite reserializes
    // regardless of redaction; the header branch above stays verbatim
    // when neither masking nor the rewrite changes the body.)
    body["model"] = Value::String(parsed.model.clone());
    let bytes = Bytes::from(body.to_string());
    let est = est_json_tokens(&bytes);
    let ctx = PassthroughCtx::new(
        &state,
        &headers,
        model,
        Some(format!("{provider}/{}", parsed.model)),
        sub,
        est,
    );
    let response =
        forward_single_provider(state, provider, sub, bytes, None, reqwest::Method::POST, ctx)
            .await;
    match redaction {
        Some(outcome) => crate::server::secret_redaction::restore_response(response, outcome),
        None => response,
    }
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
// images/edits is multipart in the spec; registering it as JSON made
// every real client 400. Raw passthrough forwards multipart verbatim
// (and still accepts JSON bodies for providers that take them).
// (raw handlers for images/edits etc. are declared with the other
// raw passthrough handlers below, after the macro definition.)
// The Endpoints catalogue advertises these three; they were unrouted (404)
// while the generic single-provider passthrough machinery already existed.
// Search has dedicated executors below; music/video remain generic
// passthrough — see catchup/TS-PARITY.md.
// declared as raw handlers below (multipart or JSON)

// ── search executors ────────────────────────────────────────────────────
//
// `/v1/search` with a normalized `{query, max_results, …}` body is
// translated per provider (7 search kinds, see `src/search.rs`)
// and answered in one shape. Routing:
//   model "search/auto" (or header `x-omniroute-provider: search`)
//     → failover across every configured search-capable connection
//       (explicit `searchProvider` tag, known search provider id, or
//       known search API host) plus env/config-keyed search providers,
//       in configuration order;
//   model "<combo>" → failover across the combo's search-capable targets;
//   model "tavily/search" (any search-capable provider) → that
//     provider's accounts in order;
//   anything else → the legacy generic passthrough, unchanged.
// A body with no query also keeps the legacy passthrough for explicit
// providers, so provider-native search bodies keep working.

#[derive(Clone)]
struct SearchCandidate {
    provider: String,
    kind: crate::search::SearchKind,
    base_url: String,
    api_key: Option<String>,
    /// Connection id, empty for an env/config credential.
    connection_id: String,
    proxy_url: Option<String>,
    /// Set when the credential is a generic-OAuth access token to be
    /// resolved (and refreshed) at dispatch time.
    oauth_connection: Option<String>,
    /// Combo step marked fallback-only-on-quota-exhaustion: held in
    /// reserve until an earlier candidate in the chain exhausts quota.
    quota_only: bool,
}

impl SearchCandidate {
    fn circuit_key(&self) -> String {
        if self.connection_id.is_empty() {
            self.provider.clone()
        } else {
            format!("{}#{}", self.provider, self.connection_id)
        }
    }
}

fn search_candidates(state: &AppState) -> Vec<SearchCandidate> {
    let mut out: Vec<SearchCandidate> = Vec::new();
    for conn in state.provider_connections.all_unmasked() {
        if !conn.enabled {
            continue;
        }
        let registry_base = state.base_url_for(&state.registry, &conn.provider);
        let base_hint = conn.base_url.as_deref().or(registry_base.as_deref());
        let Some(kind) = crate::search::SearchKind::resolve(
            conn.search_provider.as_deref(),
            &conn.provider,
            base_hint,
        ) else {
            continue;
        };
        let api_key = conn
            .api_key
            .clone()
            .filter(|k| crate::config::is_usable_api_key(k));
        let oauth_connection = if api_key.is_none()
            && crate::oauth::has_oauth_credential(&conn)
        {
            Some(conn.id.clone())
        } else {
            None
        };
        out.push(SearchCandidate {
            provider: conn.provider.clone(),
            kind,
            base_url: base_hint
                .map(str::to_string)
                .unwrap_or_else(|| kind.default_base().to_string()),
            api_key,
            connection_id: conn.id.clone(),
            proxy_url: conn.proxy_url.clone(),
            oauth_connection,
            quota_only: false,
        });
    }
    // Env/config-keyed search providers with no managed connection.
    for kind in [
        crate::search::SearchKind::Tavily,
        crate::search::SearchKind::Exa,
        crate::search::SearchKind::Brave,
        crate::search::SearchKind::Serper,
        crate::search::SearchKind::Firecrawl,
        crate::search::SearchKind::Jina,
        crate::search::SearchKind::TinyFish,
    ] {
        let provider = kind.id();
        if out.iter().any(|c| c.provider == provider) {
            continue;
        }
        if let Some(api_key) = state.config.api_key_for(provider) {
            out.push(SearchCandidate {
                provider: provider.to_string(),
                kind,
                base_url: state
                    .config
                    .base_url_for(&state.registry, provider)
                    .unwrap_or_else(|| kind.default_base().to_string()),
                api_key: Some(api_key),
                connection_id: String::new(),
                proxy_url: None,
                oauth_connection: None,
                quota_only: false,
            });
        }
    }
    out
}

/// Step restrictions a search combo expansion carries down through nested
/// combos, mirroring chat dispatch exactly: innermost pin wins,
/// innermost subset wins independently, pin and subset from
/// different levels both apply, quota-only accumulates. (The old
/// merge made conflicting pins dead and intersected subsets, so
/// search served nobody where chat served the inner account.)
#[derive(Clone, Default)]
struct SearchStepRestriction {
    pin: Option<String>,
    subset: Vec<String>,
    quota_only: bool,
}

impl SearchStepRestriction {
    /// Merge one step's metadata; `None` when the step can never be
    /// satisfied (conflicting pins, or subsets with an empty intersection).
    fn merged(
        &self,
        target: &crate::server::combos_admin::ComboTarget,
    ) -> Option<Self> {
        Some(Self {
            pin: target.connection_id.clone().or_else(|| self.pin.clone()),
            subset: if target.allowed_connection_ids.is_empty() {
                self.subset.clone()
            } else {
                target.allowed_connection_ids.clone()
            },
            quota_only: self.quota_only || target.fallback_only_on_quota_exhaustion,
        })
    }

    fn admits(&self, candidate: &SearchCandidate) -> bool {
        if let Some(pin) = &self.pin {
            if candidate.connection_id != *pin {
                return false;
            }
        }
        self.subset.is_empty() || self.subset.contains(&candidate.connection_id)
    }
}

/// Steps of the named combo (managed enabled first, then config), with
/// legacy `providers` strings lifted to default-metadata steps.
fn search_combo_steps(
    state: &AppState,
    name: &str,
) -> Option<Vec<crate::server::combos_admin::ComboTarget>> {
    let lift = |providers: &[String]| {
        providers
            .iter()
            .map(|target| crate::server::combos_admin::ComboTarget {
                target: target.clone(),
                enabled: true,
                ..Default::default()
            })
            .collect::<Vec<_>>()
    };
    if let Some(combo) = state
        .combos
        .list()
        .into_iter()
        .find(|c| c.enabled && c.name == name)
    {
        if combo.providers.is_empty() {
            return Some(combo.targets);
        }
        // Dispatch expands `providers`; targets are metadata
        // matched positionally by spec. A stale targets mirror
        // must not hide a providers-only search member (or
        // resurrect a targets-only one chat would not serve).
        let mut meta: std::collections::HashMap<
            &str,
            std::collections::VecDeque<&crate::server::combos_admin::ComboTarget>,
        > = std::collections::HashMap::new();
        for target in combo.targets.iter().filter(|t| t.enabled) {
            meta.entry(target.target.as_str()).or_default().push_back(target);
        }
        return Some(
            combo
                .providers
                .iter()
                .map(|spec| {
                    let spec_name = spec
                        .rsplit_once('=')
                        .map(|(head, _)| head)
                        .filter(|head| !head.is_empty())
                        .unwrap_or(spec.as_str());
                    let target = meta
                        .get_mut(spec.as_str())
                        .and_then(|queue| queue.pop_front())
                        .or_else(|| {
                            meta.get_mut(spec_name).and_then(|queue| queue.pop_front())
                        });
                    match target {
                        Some(target) => target.clone(),
                        None => crate::server::combos_admin::ComboTarget {
                            target: spec.clone(),
                            enabled: true,
                            ..Default::default()
                        },
                    }
                })
                .collect(),
        );
    }
    state
        .config
        .combos
        .iter()
        .find(|c| c.name == name)
        .map(|combo| lift(&combo.providers))
}

/// Expand a named search combo into candidates, honoring every step
/// restriction chat dispatch honors: enabled, active-hours schedule,
/// hidden, connection pin, account subset, quota-only reserve, and nested
/// combo steps (bounded by the same depth/cycle rules). `None` when
/// `model` names no combo; `Some(empty)` when it does but no step is
/// usable right now, so the caller can fail honestly instead of silently
/// substituting an unrestricted account.
fn search_combo_candidates(
    state: &AppState,
    model: &str,
) -> Option<Vec<SearchCandidate>> {
    let name = model.strip_prefix("combo/").unwrap_or(model);
    search_combo_steps(state, name)?;
    let all = search_candidates(state);
    let now = crate::router::schedule::now_unix();
    let mut out: Vec<SearchCandidate> = Vec::new();
    let mut chain = vec![name.to_string()];
    expand_search_combo(
        state,
        name,
        &SearchStepRestriction::default(),
        0,
        &mut chain,
        &all,
        now,
        &mut out,
    );
    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn expand_search_combo(
    state: &AppState,
    name: &str,
    inherited: &SearchStepRestriction,
    depth: usize,
    chain: &mut Vec<String>,
    all: &[SearchCandidate],
    now: i64,
    out: &mut Vec<SearchCandidate>,
) {
    let Some(steps) = search_combo_steps(state, name) else {
        return;
    };
    for step in &steps {
        if !step.enabled || step.hidden {
            continue;
        }
        if let Some(schedule) = &step.schedule {
            if !schedule.is_active_at(now) {
                continue;
            }
        }
        let Some(restriction) = inherited.merged(step) else {
            continue;
        };
        let target = step.target.trim();
        let spec_name = target
            .rsplit_once('=')
            .map(|(head, _)| head)
            .filter(|head| !head.is_empty())
            .unwrap_or(target);
        let head = spec_name.split('/').next().unwrap_or(spec_name);
        // A registered provider always wins over a same-named combo,
        // mirroring chat expansion; anything else naming a combo expands
        // recursively instead of being silently dropped.
        if !state.registry.contains(head) {
            let nested_name = spec_name.strip_prefix("combo/").unwrap_or(spec_name);
            if search_combo_steps(state, nested_name).is_some() {
                if depth >= crate::router::combo::MAX_COMBO_DEPTH
                    || chain.iter().any(|seen| seen == nested_name)
                {
                    continue;
                }
                chain.push(nested_name.to_string());
                expand_search_combo(
                    state,
                    nested_name,
                    &restriction,
                    depth + 1,
                    chain,
                    all,
                    now,
                    out,
                );
                chain.pop();
                continue;
            }
        }
        let parsed = parse_model_with_registry(state, spec_name);
        let provider = parsed
            .provider
            .clone()
            .unwrap_or_else(|| spec_name.to_string());
        for candidate in all
            .iter()
            .filter(|c| search_candidate_matches_provider(c, &provider))
            .filter(|c| restriction.admits(c))
            .filter(|c| {
                !search_candidate_identity_ids(c).iter().any(|id| {
                        state.model_is_hidden(id, "search")
                            || state.model_is_hidden(id, &parsed.model)
                    })
            })
        {
            let mut candidate = candidate.clone();
            candidate.quota_only = restriction.quota_only;
            if !out.iter().any(|existing: &SearchCandidate| {
                existing.provider == candidate.provider
                    && existing.connection_id == candidate.connection_id
                    && existing.quota_only == candidate.quota_only
            }) {
                out.push(candidate);
            }
        }
    }
}

/// A candidate answers to `provider` by identity, or by a kind alias
/// derived from its own provider-id spelling (`tavily-search` answers
/// to `tavily`). A kind from an explicit tag or base host never makes
/// a differently-named connection answer to that provider.
fn search_candidate_identity_ids(c: &SearchCandidate) -> Vec<&str> {
    let mut ids = vec![c.provider.as_str()];
    if crate::search::SearchKind::for_provider(&c.provider) == Some(c.kind)
        && c.kind.id() != c.provider
    {
        ids.push(c.kind.id());
    }
    ids
}

fn search_candidate_matches_provider(c: &SearchCandidate, provider: &str) -> bool {
    // Provider spelling is case-insensitive on the search surface
    // (`TAVILY`, `Tavily-Search`), like the admission verdicts.
    search_candidate_identity_ids(c)
        .iter()
        .any(|id| id.eq_ignore_ascii_case(provider))
}

/// Whether `provider` can serve normalized search (known search
/// provider, or a connection tagged/pointed at a search API).
fn provider_is_search_capable(state: &AppState, provider: &str) -> bool {
    crate::search::SearchKind::for_provider(provider).is_some()
        || search_candidates(state)
            .iter()
            .any(|c| search_candidate_matches_provider(c, provider))
}

fn search_ctx(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    label: String,
    req: &crate::search::SearchRequest,
) -> PassthroughCtx {
    PassthroughCtx::new(
        state,
        headers,
        label,
        None,
        "search",
        (req.query.len() as u64 / 4).max(1),
    )
}

/// Terminal search verdict: a 429 always carries Retry-After —
/// the earliest quota signal seen (local denial or upstream
/// header), never a later candidate's longer wait and never
/// headerless. Non-429 verdicts keep their own shape.
fn search_terminal_error(
    last_error: Option<ApiError>,
    held_quota_only: bool,
    quota_retry_after_ms: Option<u64>,
) -> ApiError {
    let mut error = last_error.unwrap_or_else(|| {
        if held_quota_only {
            ApiError::new(
                503,
                "quota-only search fallback held until an earlier candidate exhausts quota",
            )
        } else {
            ApiError::new(502, "all search providers failed")
        }
    });
    if matches!(error.status, 429 | 402 | 403) {
        let existing = error
            .rate_limit
            .as_ref()
            .and_then(|signal| signal.retry_after_ms)
            .filter(|ms| *ms > 0);
        let signal_ms = match (existing, quota_retry_after_ms.filter(|ms| *ms > 0)) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            // Only a 429 floors to a beat; a 402/403 with no
            // known wait promises no instant.
            (None, None) if error.status == 429 => 1_000,
            (None, None) => return error,
        };
        let signal = error.rate_limit.get_or_insert_with(Default::default);
        signal.retry_after_ms = Some(signal_ms);
        if signal.source.is_empty() {
            signal.source = "retry-after".to_string();
        }
    }
    error
}

/// Fold one search admission denial into the terminal slots.
/// A true quota denial outranks a Busy (in-flight) sibling in
/// the naming slot however soon the sibling frees, but the
/// Retry-After signal is the earliest freeing lane: naming
/// quota must not over-wait a busy sibling that frees sooner.
fn note_search_denial(
    quota_denial: &mut Option<(u64, &'static str, bool)>,
    quota_retry_after_ms: &mut Option<u64>,
    denial: (u64, &'static str, bool),
) {
    let replace = match *quota_denial {
        None => true,
        Some((known, _, known_quota)) => {
            (denial.2 && !known_quota) || (denial.2 == known_quota && denial.0 < known)
        }
    };
    if replace {
        *quota_denial = Some(denial);
    }
    if denial.0 > 0 {
        *quota_retry_after_ms =
            Some(quota_retry_after_ms.map_or(denial.0, |known| known.min(denial.0)));
    }
}

/// BLOCK7: a search candidate's local pre-dispatch failure
/// (OAuth credential resolution, refresh after a sibling's
/// verdict) must not overwrite an already-dispatched verdict —
/// above all a quota 429 with its Retry-After. The first
/// verdict stands; local errors only fill an empty slot.
/// Admission denials already fold through `note_search_denial`
/// without touching `last_error`, and a dispatched B verdict
/// still replaces A through the normal path.
fn note_search_local_error(last_error: &mut Option<ApiError>, error: ApiError) {
    if last_error.is_none() {
        *last_error = Some(error);
    }
}

/// BLOCK9: carry one search quota verdict (402, or a
/// quota-classified 403 — a bare 403 stays permission): it
/// unlocks the quota-only reserve and its Retry-After folds
/// into the earliest known wait, on the error and in the
/// request-level signal alike.
fn note_search_quota_verdict(
    quota_seen: &mut bool,
    quota_retry_after_ms: &mut Option<u64>,
    error: &mut ApiError,
    retry_after_ms: Option<u64>,
) {
    *quota_seen = true;
    if let Some(signal_ms) = retry_after_ms.filter(|ms| *ms > 0) {
        *quota_retry_after_ms =
            Some(quota_retry_after_ms.map_or(signal_ms, |known| known.min(signal_ms)));
        error.rate_limit = Some(crate::router::ratelimit::RateLimitSignal {
            retry_after_ms: Some(signal_ms),
            source: "retry-after".to_string(),
            ..Default::default()
        });
    }
}

async fn execute_search(
    state: Arc<AppState>,
    candidates: Vec<SearchCandidate>,
    req: crate::search::SearchRequest,
    mut ctx: PassthroughCtx,
) -> axum::response::Response {
    use crate::errors::FailureKind;
    if candidates.is_empty() {
        ctx.log(&state, None, None, 503, Default::default());
        return ApiError::new(
            503,
            "no search provider configured: add a search-provider \
             connection (or set searchProvider on a connection)",
        )
        .into_response();
    }
    // Cooling candidates are skipped while a healthy one exists; when
    // every candidate is cooling they are still tried (the verdict may
    // be stale), matching account selection's fallback.
    // Filters a provider cannot honour exclude it; if none can, the
    // client gets a 400 naming the filter instead of silently
    // unfiltered results.
    let supported: Vec<SearchCandidate> = candidates
        .iter()
        .filter(|c| req.unsupported_for(c.kind).is_none())
        .cloned()
        .collect();
    if supported.is_empty() && !candidates.is_empty() {
        let param = req
            .unsupported_for(candidates[0].kind)
            .unwrap_or("query");
        ctx.log(&state, None, None, 400, Default::default());
        return ApiError::unsupported_param(param, "search").into_response();
    }
    let candidates = supported;
    let available: Vec<&SearchCandidate> = candidates
        .iter()
        .filter(|c| state.circuits.cooldown_remaining_ms(&c.circuit_key()) <= 0)
        .collect();
    let ordered: Vec<&SearchCandidate> = if available.is_empty() {
        candidates.iter().collect()
    } else {
        available
    };
    // Reserve last, stable: a quota-only candidate declared
    // before the normal sibling that must exhaust quota first
    // was held, skipped, and never revisited in this request.
    let reserve_flags: Vec<bool> = ordered.iter().map(|c| c.quota_only).collect();
    let ordered: Vec<&SearchCandidate> =
        crate::router::combo::quota_only_last_order(&reserve_flags)
            .into_iter()
            .map(|index| ordered[index])
            .collect();

    let mut last_error: Option<ApiError> = None;
    let mut last_provider: Option<String> = None;
    let mut last_account: Option<String> = None;
    let mut quota_denial: Option<(u64, &'static str, bool)> = None;
    // Earliest freeing signal (local denial incl. busy, or
    // upstream 429 Retry-After): the terminal 429 promises
    // that, not the last candidate's longer wait.
    let mut quota_retry_after_ms: Option<u64> = None;
    let mut dispatched_any = false;
    // Quota-only combo steps are a reserve: tried only after an earlier
    // candidate actually exhausts quota (admission denial or upstream
    // 429), never as a plain failover for auth/server/network failures.
    let mut quota_seen = false;
    let mut held_quota_only = false;
    for cand in ordered {
        if cand.quota_only && !quota_seen {
            held_quota_only = true;
            continue;
        }
        // Resolve the credential. A generic-OAuth connection refreshes
        // here (single-flight, before expiry); a refresh failure fails
        // this candidate over instead of locking the request out.
        let mut oauth_token: Option<String> = None;
        let mut api_key = cand.api_key.clone();
        if api_key.is_none() {
            if let Some(conn_id) = &cand.oauth_connection {
                match state.oauth.credentials(&state, conn_id, None).await {
                    Ok(creds) => {
                        oauth_token = creds
                            .access_token
                            .filter(|t| !t.trim().is_empty());
                        api_key = oauth_token.clone();
                    }
                    Err(e) => {
                        note_search_local_error(&mut last_error, e);
                        continue;
                    }
                }
            }
        }
        // One dispatch, plus exactly one refresh-and-retry when an
        // OAuth access token is rejected with 401.
        for attempt in 0..2 {
            // Quota admission per dispatch (the 401 refresh-retry is a
            // second upstream request and charges again), against the
            // candidate's own connection — credential, proxy and budget
            // all belong to the same account.
            let quota_key = if cand.connection_id.is_empty() {
                cand.provider.clone()
            } else {
                cand.connection_id.clone()
            };
            let permit = match admit_passthrough(&state, &cand.provider, &quota_key, ctx.est_tokens)
            {
                Ok(permit) => permit,
                Err(denial) => {
                    quota_seen |= denial.2;
                    note_search_denial(&mut quota_denial, &mut quota_retry_after_ms, denial);
                    break;
                }
            };
            dispatched_any = true;
            last_provider = Some(cand.provider.clone());
            last_account = (!cand.connection_id.is_empty()).then(|| cand.connection_id.clone());
            let upstream = crate::search::build_request(
                cand.kind,
                &cand.base_url,
                api_key.as_deref(),
                &req,
            );
            let dispatched = crate::upstream::subscription::dispatch(
                &state,
                &cand.provider,
                &cand.connection_id,
                cand.proxy_url.as_deref(),
                &upstream.url,
                upstream.method,
                upstream.headers,
                upstream.body,
                state.request_timeout_for(&cand.connection_id),
                "search provider unavailable",
            )
            .await;
            let response = match dispatched {
                Ok(r) => r,
                Err(e) => {
                    permit.release(0, 0);
                    // Egress resolution/throttle or connect/
                    // egress transport failed before the
                    // upstream saw the request (BLOCK9):
                    // local, never overwrites a prior
                    // dispatched (quota) verdict, no cooldown.
                    if e.code == crate::upstream::egress::EGRESS_ERROR_CODE
                        || e.code == "egress_throttle"
                        || e.code == crate::upstream::executor::CONNECT_PHASE_CODE
                    {
                        note_search_local_error(&mut last_error, e);
                        break;
                    }
                    state.circuits.record_failure(
                        &cand.circuit_key(),
                        FailureKind::Network,
                        false,
                        crate::registry::AuthType::ApiKey,
                    );
                    last_error = Some(e);
                    break;
                }
            };
            let status = response.status().as_u16();
            if status == 401 && attempt == 0 {
                if let (Some(conn_id), Some(rejected)) =
                    (&cand.oauth_connection, &oauth_token)
                {
                    match state
                        .oauth
                        .credentials(&state, conn_id, Some(rejected))
                        .await
                    {
                        Ok(creds) => {
                            oauth_token = creds
                                .access_token
                                .filter(|t| !t.trim().is_empty());
                            api_key = oauth_token.clone();
                            permit.release(0, 0);
                            continue;
                        }
                        Err(e) => {
                            permit.release(0, 0);
                            note_search_local_error(&mut last_error, e);
                            break;
                        }
                    }
                }
            }
            if !(200..300).contains(&status) {
                permit.release(0, 0);
                // The upstream's Retry-After (delta-seconds or
                // HTTP-date) is the client's wait and the circuit's
                // cooldown; dropping it left search 429s headerless.
                let retry_after_ms = response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| {
                        crate::router::ratelimit::parse_retry_after(
                            v,
                            crate::router::quota::now_ms(),
                        )
                    })
                    .filter(|ms| *ms > 0);
                // BLOCK9: a 403 is a quota verdict only when
                // its body carries a terminal-quota code/phrase
                // (bare 403 stays permission). Read capped for
                // classification only — never relay the body:
                // it can echo the key.
                let quota_403 = if status == 403 {
                    let body_text =
                        response.text_capped(64 * 1024).await.unwrap_or_default();
                    passthrough_quota_verdict(status, &body_text)
                } else {
                    false
                };
                let kind = match status {
                    403 if quota_403 => Some(FailureKind::Payment),
                    401 | 403 => Some(FailureKind::Auth),
                    402 => Some(FailureKind::Payment),
                    429 => Some(FailureKind::RateLimit),
                    500..=599 => Some(FailureKind::Server),
                    _ => None,
                };
                if let Some(kind) = kind {
                    state.circuits.record_failure_with_retry_after(
                        &cand.circuit_key(),
                        kind,
                        false,
                        crate::registry::AuthType::ApiKey,
                        retry_after_ms.map(std::time::Duration::from_millis),
                    );
                }
                let mut error = ApiError::new(
                    status,
                    format!(
                        "search provider '{}' returned {status}",
                        cand.provider
                    ),
                );
                if status == 402 || quota_403 {
                    // Payment/quota verdict (BLOCK9: incl.
                    // quota-classified 403): unlocks the
                    // quota-only reserve and carries its
                    // Retry-After like a 429.
                    note_search_quota_verdict(
                        &mut quota_seen,
                        &mut quota_retry_after_ms,
                        &mut error,
                        retry_after_ms,
                    );
                }
                if status == 429 {
                    quota_seen = true;
                    // No header: the circuit cooldown just recorded
                    // is the honest wait, never a bare 429.
                    let signal_ms = retry_after_ms.unwrap_or_else(|| {
                        (state.circuits.cooldown_remaining_ms(&cand.circuit_key()).max(1))
                            as u64
                    });
                    quota_retry_after_ms = Some(
                        quota_retry_after_ms.map_or(signal_ms, |known| known.min(signal_ms)),
                    );
                    error.rate_limit = Some(crate::router::ratelimit::RateLimitSignal {
                        retry_after_ms: Some(signal_ms),
                        source: "retry-after".to_string(),
                        ..Default::default()
                    });
                }
                last_error = Some(error);
                break;
            }
            let text = match response.text_capped(4 * 1024 * 1024).await {
                Ok(t) => t,
                Err(_) => {
                    permit.release(0, 0);
                    last_error = Some(ApiError::new(
                        502,
                        format!(
                            "search provider '{}' returned an unreadable body",
                            cand.provider
                        ),
                    ));
                    break;
                }
            };
            let parsed: Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(_) => {
                    permit.release(0, 0);
                    last_error = Some(ApiError::new(
                        502,
                        format!(
                            "search provider '{}' returned invalid JSON",
                            cand.provider
                        ),
                    ));
                    break;
                }
            };
            match crate::search::normalize_response(cand.kind, &req, &parsed) {
                Some(mut normalized) => {
                    permit.release(ctx.est_tokens, 0);
                    ctx.routed_model = Some(format!("{}/search", cand.provider));
                    ctx.log(
                        &state,
                        Some(&cand.provider),
                        last_account.clone(),
                        200,
                        // Estimate settles quota above; history logs
                        // unknown usage as unknown, not as a guess.
                        crate::state::TokenUsage::default(),
                    );
                    state
                        .circuits
                        .record_success_since(&cand.circuit_key(), Some(ctx.started));
                    normalized["provider"] = serde_json::json!(cand.provider);
                    normalized["search_provider"] =
                        serde_json::json!(cand.kind.id());
                    normalized["model"] =
                        serde_json::json!(format!("{}/search", cand.provider));
                    return axum::Json(normalized).into_response();
                }
                None => {
                    permit.release(0, 0);
                    last_error = Some(ApiError::new(
                        502,
                        format!(
                            "search provider '{}' returned an unexpected shape",
                            cand.provider
                        ),
                    ));
                    break;
                }
            }
        }
    }
    if !dispatched_any {
        if let Some((retry_after_ms, limit, _quota)) = quota_denial {
            ctx.log(&state, None, None, 429, Default::default());
            return quota_denied_response(
                retry_after_ms,
                limit,
                quota_retry_after_ms.unwrap_or(retry_after_ms),
            );
        }
    }
    let error = search_terminal_error(last_error, held_quota_only, quota_retry_after_ms);
    ctx.log(
        &state,
        last_provider.as_deref(),
        last_account,
        error.status,
        crate::state::TokenUsage::default(),
    );
    error.into_response()
}

/// Deny-whole scope verdict for search candidates (Pedro: a
/// restricted key reaching any combo member outside its allow
/// lists is refused whole, never narrowed to the allowed members
/// — the old filter did exactly that narrowing). `unscoped` means
/// the caller named the whole route (search/auto or a combo the
/// key may use), waiving the model list, never the provider list.
fn admit_search_candidates(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    candidates: Vec<SearchCandidate>,
    unscoped: bool,
    label: &str,
) -> Result<Vec<SearchCandidate>, axum::response::Response> {
    let Some(entry) = crate::server::auth::model_access_entry(state, headers) else {
        return Ok(candidates);
    };
    let outside = candidates.iter().any(|c| {
        // Provider identity only: a search kind derived from a tag
        // or base host must never widen a key's provider scope to
        // a differently-named connection.
        !search_candidate_identity_ids(c).iter().any(|id| {
            entry.provider_access_allows(id)
                && (unscoped || state.api_keys.admits_search_candidate(&entry, id))
        })
    });
    if outside {
        let e = if entry.allowed_providers.is_empty() {
            crate::errors::ApiError::model_not_allowed(&entry.name, label)
        } else {
            crate::errors::ApiError::provider_not_allowed(
                &entry.name,
                label,
                &entry.allowed_providers,
            )
        };
        return Err(e.into());
    }
    Ok(candidates)
}

/// Configured step providers of a named search combo, judged
/// before pruning (disabled steps excepted — the operator removed
/// them; hidden/schedule/pin/subset pruning must not narrow the
/// combo for a scoped key). `None` = not a combo; a cycle/depth
/// overflow yields an empty-string sentinel that no scope admits.
fn search_configured_providers(state: &AppState, model: &str) -> Option<Vec<String>> {
    fn expand(
        state: &AppState,
        name: &str,
        depth: usize,
        chain: &mut Vec<String>,
        out: &mut Vec<String>,
    ) {
        let Some(steps) = search_combo_steps(state, name) else {
            return;
        };
        for step in &steps {
            if !step.enabled || step.target.trim().is_empty() {
                continue;
            }
            let target = step.target.trim();
            let spec_name = target
                .rsplit_once('=')
                .map(|(head, _)| head)
                .filter(|head| !head.is_empty())
                .unwrap_or(target);
            let head = spec_name.split('/').next().unwrap_or(spec_name);
            if !state.registry.contains(head) {
                let nested = spec_name.strip_prefix("combo/").unwrap_or(spec_name);
                if search_combo_steps(state, nested).is_some() {
                    if depth >= crate::router::combo::MAX_COMBO_DEPTH
                        || chain.iter().any(|seen| seen == nested)
                    {
                        out.push(String::new());
                        continue;
                    }
                    chain.push(nested.to_string());
                    expand(state, nested, depth + 1, chain, out);
                    chain.pop();
                    continue;
                }
            }
            let parsed = parse_model_with_registry(state, spec_name);
            out.push(
                parsed
                    .provider
                    .unwrap_or_else(|| state.resolve_provider_token(head)),
            );
        }
    }
    let name = model.strip_prefix("combo/").unwrap_or(model);
    search_combo_steps(state, name)?;
    let mut out = Vec::new();
    expand(state, name, 0, &mut vec![name.to_string()], &mut out);
    Some(out)
}

/// Deny-whole verdict over a search combo's configured members.
fn admit_search_configured(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    model: &str,
    unscoped: bool,
) -> Result<(), axum::response::Response> {
    let Some(entry) = crate::server::auth::model_access_entry(state, headers) else {
        return Ok(());
    };
    let Some(providers) = search_configured_providers(state, model) else {
        return Ok(());
    };
    let outside = providers.iter().any(|id| {
        // Same identity spellings as candidate admission
        // (`tavily-search` answers to `tavily`).
        let kind_id = crate::search::SearchKind::for_provider(id).map(|k| k.id());
        let ids = std::iter::once(id.as_str()).chain(kind_id);
        id.is_empty()
            || !ids.clone().any(|id| {
                entry.provider_access_allows(id)
                    && (unscoped || state.api_keys.admits_search_candidate(&entry, id))
            })
    });
    if outside {
        let e = if entry.allowed_providers.is_empty() {
            crate::errors::ApiError::model_not_allowed(&entry.name, model)
        } else {
            crate::errors::ApiError::provider_not_allowed(
                &entry.name,
                model,
                &entry.allowed_providers,
            )
        };
        return Err(e.into());
    }
    Ok(())
}

/// `POST /v1/search` — normalized search executors with failover;
/// unknown providers and query-less bodies keep the legacy passthrough.
pub async fn passthrough_search(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: ApiBytes,
) -> axum::response::Response {
    if let Err(e) = crate::server::auth::require(&state, &headers) {
        return e.into();
    }
    if let Some(e) = crate::server::auth::spend_limit_error(&state, &headers) {
        return e.into();
    }
    // Secret redaction over the JSON body (the query is request content
    // sent onward to a search provider). The inner handler's passthrough
    // fallback masks again, which is a no-op over labels.
    let mut redaction = None;
    let bytes = match parse_body(&bytes.0) {
        Ok(body) => {
            let (body, outcome) = crate::server::secret_redaction::mask_request_off_worker(
                state.clone(),
                headers.clone(),
                body,
                false,
                bytes.0.len(),
            )
            .await;
            match outcome {
                Ok(outcome) => {
                    let forwarded = if outcome.as_ref().is_some_and(|o| o.request_masked) {
                        Bytes::from(body.to_string())
                    } else {
                        bytes.0.clone()
                    };
                    redaction = outcome;
                    forwarded
                }
                Err(e) => return e.into(),
            }
        }
        Err(_) => bytes.0,
    };
    let response = passthrough_search_inner(state, headers, bytes).await;
    match redaction {
        Some(outcome) => crate::server::secret_redaction::restore_response(response, outcome),
        None => response,
    }
}

/// Validation applies only where the normalized executor will run.
/// Legacy passthrough bodies are provider-native and forwarded
/// verbatim; validating them against the normalized shape 400'd
/// fields the upstream would have honoured.
fn search_validation_error(body: &Value) -> Option<axum::response::Response> {
    crate::search::SearchRequest::validate(body).err().map(|param| {
        ApiError::invalid_param(&param, format!("invalid search parameter: {param}"))
            .into_response()
    })
}

async fn passthrough_search_inner(
    state: Arc<AppState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> axum::response::Response {
    // Header routing first, mirroring the passthrough priority.
    if let Some(p) = headers
        .get("x-omniroute-provider")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        if p.eq_ignore_ascii_case("search") || p.eq_ignore_ascii_case("search/auto") {
            let body = match parse_body(&bytes) {
                Ok(b) => b,
                Err(e) => return e.into(),
            };
            let Some(req) = crate::search::SearchRequest::parse(&body) else {
                return ApiError::new(400, "search requires a 'query' field").into();
            };
            if let Some(r) = search_validation_error(&body) {
                return r;
            }
            let unscoped = crate::server::auth::model_access_entry(&state, &headers)
                .is_some_and(|entry| {
                    state.api_keys.admits_search_route(&entry)
                });
            let candidates = match admit_search_candidates(
                &state,
                &headers,
                search_candidates(&state)
                    .into_iter()
                    .filter(|c| c.api_key.is_some() || c.oauth_connection.is_some())
                    .collect(),
                unscoped,
                "search/auto",
            ) {
                Ok(c) => c,
                Err(r) => return r,
            };
            return execute_search(state.clone(), candidates, req.clone(), search_ctx(&state, &headers, "search/auto".to_string(), &req)).await;
        }
        let parsed = state.parse_model(p);
        let provider = parsed.provider.unwrap_or_else(|| state.resolve_provider_token(p));
        if provider_is_search_capable(&state, &provider) {
            if let Ok(body) = parse_body(&bytes) {
                if let Some(req) = crate::search::SearchRequest::parse(&body) {
                    if let Some(r) = search_validation_error(&body) {
                        return r;
                    }
                    if !search_provider_scope_allows(&state, &headers, &provider) {
                        return scope_denied_error(
                            &state,
                            &headers,
                            &provider,
                            &format!("{provider}/search"),
                        )
                        .into();
                    }
                    let candidates: Vec<SearchCandidate> = search_candidates(&state)
                        .into_iter()
                        .filter(|c| search_candidate_matches_provider(c, &provider))
                        .collect();
                    return execute_search(state.clone(), candidates, req.clone(), search_ctx(&state, &headers, format!("{provider}/search"), &req)).await;
                }
            }
        }
        return passthrough(state, headers, bytes, "search").await;
    }

    let body = match parse_body(&bytes) {
        Ok(b) => b,
        Err(e) => return e.into(),
    };
    let model = body
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if model.is_empty() {
        // Legacy verdict: passthrough endpoints require a model.
        return passthrough(state, headers, bytes, "search").await;
    }
    let Some(req) = crate::search::SearchRequest::parse(&body) else {
        // No query: a provider-native body keeps the old passthrough.
        return passthrough(state, headers, bytes, "search").await;
    };

    if model.eq_ignore_ascii_case("search") || model.eq_ignore_ascii_case("search/auto") {
        if let Some(r) = search_validation_error(&body) {
            return r;
        }
        let unscoped = crate::server::auth::model_access_entry(&state, &headers)
            .is_some_and(|entry| {
                state.api_keys.admits_search_route(&entry)
            });
        let candidates = match admit_search_candidates(
            &state,
            &headers,
            search_candidates(&state)
                .into_iter()
                .filter(|c| c.api_key.is_some() || c.oauth_connection.is_some())
                .collect(),
            unscoped,
            "search/auto",
        ) {
            Ok(c) => c,
            Err(r) => return r,
        };
        return execute_search(state.clone(), candidates, req.clone(), search_ctx(&state, &headers, "search/auto".to_string(), &req)).await;
    }

    // A named combo whose targets include search providers fails over
    // across those targets, in combo order, honoring each step's pin,
    // subset, schedule, hidden and quota-only restrictions (nested steps
    // included) exactly as chat dispatch does.
    if let Some(candidates) = search_combo_candidates(&state, &model) {
        if let Some(r) = search_validation_error(&body) {
            return r;
        }
        if candidates.is_empty() {
            return ApiError::new(
                400,
                format!(
                    "combo '{model}' has no usable search-capable targets \
                     (steps may be disabled, hidden, outside their active \
                     hours, or pinned/restricted to unavailable accounts)"
                ),
            )
            .into();
        }
        let unscoped = crate::server::auth::model_access_entry(&state, &headers)
            .is_some_and(|entry| state.api_keys.admits_model(&entry, &model, true));
        if let Err(r) = admit_search_configured(&state, &headers, &model, unscoped) {
            return r;
        }
        let candidates = match admit_search_candidates(
            &state,
            &headers,
            candidates,
            unscoped,
            &model,
        ) {
            Ok(c) => c,
            Err(r) => return r,
        };
        return execute_search(state.clone(), candidates, req.clone(), search_ctx(&state, &headers, model.clone(), &req)).await;
    }

    let parsed = parse_model_with_registry(&state, &model);
    let provider = match parsed.provider.clone() {
        Some(provider) => provider,
        // `TAVILY/search`: the registry token is case-sensitive, the
        // search surface is not.
        None => match model.split_once('/') {
            Some((head, rest))
                if !rest.is_empty()
                    && crate::search::SearchKind::for_provider(head).is_some() =>
            {
                head.to_ascii_lowercase()
            }
            _ => return passthrough(state, headers, bytes, "search").await,
        },
    };
    if !provider_is_search_capable(&state, &provider) {
        // Legacy passthrough: provider-native fields go verbatim,
        // unvalidated against the normalized shape.
        return passthrough(state, headers, bytes, "search").await;
    }
    if let Some(r) = search_validation_error(&body) {
        return r;
    }
    // Search verdict, not the generic model verdict: the body
    // remainder (`search`, a native model name, …) must not let a
    // bare allow entry admit this provider's search surface.
    if !search_provider_scope_allows(&state, &headers, &provider) {
        return scope_denied_error(&state, &headers, &provider, &model).into();
    }
    let mut candidates: Vec<SearchCandidate> = search_candidates(&state)
        .into_iter()
        .filter(|c| search_candidate_matches_provider(c, &provider))
        .collect();
    if candidates.is_empty() {
        // Known search provider named explicitly but nothing configured:
        // dispatch keyless to its registry base so the upstream verdict
        // (401) surfaces, exactly like the old passthrough did.
        if let Some(kind) = crate::search::SearchKind::for_provider(&provider) {
            candidates.push(SearchCandidate {
                provider: provider.clone(),
                kind,
                base_url: state
                    .config
                    .base_url_for(&state.registry, &provider)
                    .unwrap_or_else(|| kind.default_base().to_string()),
                api_key: state.config.api_key_for(&provider),
                connection_id: String::new(),
                proxy_url: None,
                oauth_connection: None,
                quota_only: false,
            });
        }
    }
    execute_search(state.clone(), candidates, req.clone(), search_ctx(&state, &headers, model.clone(), &req)).await
}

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
    if let Some(e) = crate::server::auth::spend_limit_error(&state, &headers) {
        return e.into();
    }
    let (provider, model) = match resolve_passthrough_provider(&state, &headers, &bytes) {
        Ok(v) => v,
        // Stock files/uploads shapes carry no model field at all.
        Err(e) if matches!(sub, "files" | "uploads") => {
            match default_passthrough_provider(&state, &headers, sub) {
                Some(provider) => (provider, None),
                None => return e.into(),
            }
        }
        Err(e) => return e.into(),
    };
    if !scope_allows(&state, &headers, &provider, model.as_deref()) {
        return scope_denied_error(
            &state,
            &headers,
            &provider,
            model.as_deref().unwrap_or(&provider),
        )
        .into();
    }
    let ct = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    // JSON-bodied raw routes (speech text input, OCR) get the same
    // redaction as every other content surface; multipart/binary bodies
    // are forwarded untouched.
    let mut redaction = None;
    let bytes = if ct.as_deref().is_some_and(|c| c.contains("json")) {
        match parse_body(&bytes) {
            Ok(body) => {
                // Raw routes skipped validation entirely: speech with
                // no input/voice forwarded happily.
                if let Err(e) = validate_aux_body(sub, &body) {
                    return e.into();
                }
                let (body, outcome) =
                    crate::server::secret_redaction::mask_request_off_worker(
                        state.clone(),
                        headers.clone(),
                        body,
                        false,
                        bytes.len(),
                    )
                    .await;
                match outcome {
                    Ok(outcome) => {
                        let forwarded = if outcome.as_ref().is_some_and(|o| o.request_masked) {
                            Bytes::from(body.to_string())
                        } else {
                            bytes.clone()
                        };
                        redaction = outcome;
                        forwarded
                    }
                    Err(e) => return e.into(),
                }
            }
            // Content-Type says JSON: unparseable is a 400, not a
            // verbatim forward labelled application/json.
            Err(e) => return e.into(),
        }
    } else if ct
        .as_deref()
        .is_some_and(|c| c.starts_with("multipart/form-data"))
    {
        match mask_multipart_text_fields(&state, &headers, &bytes, ct.as_deref()) {
            Ok((masked, outcome)) => {
                redaction = outcome;
                masked
            }
            Err(e) => return e.into(),
        }
    } else {
        // Binary/non-JSON body: nothing to mask inbound, but the
        // textual response still gets output masking.
        match crate::server::secret_redaction::output_mask_outcome(&state, &headers) {
            Ok(outcome) => redaction = outcome,
            Err(e) => return e.into(),
        }
        bytes
    };
    // `/audio/translations` is the one raw route that cannot relay the body
    // verbatim: the client sends a routing id (`openai/whisper-1`) but Whisper
    // only accepts the native name (`whisper-1`). Parity with
    // open-sse/handlers/audioTranslation.ts, which rebuilds the form with
    // `model: modelId` instead of forwarding the request through.
    let is_multipart = ct
        .as_deref()
        .is_some_and(|c| c.starts_with("multipart/form-data"));
    if is_multipart {
        let ct_ref = ct.as_deref();
        if multipart_field_count(&bytes, ct_ref, "model") > 1 {
            return ApiError::invalid_param(
                "model",
                "duplicate model form fields are not allowed",
            )
            .into();
        }
        if matches!(
            sub,
            "audio/transcriptions"
                | "audio/translations"
                | "images/edits"
                | "images/variations"
                | "files"
                | "uploads"
        ) && !multipart_part_nonempty(&bytes, ct_ref, "file")
            && !multipart_part_nonempty(&bytes, ct_ref, "image")
            && !multipart_part_nonempty(&bytes, ct_ref, "data")
        {
            return ApiError::invalid_param(
                "file",
                format!("a non-empty file part is required for /v1/{sub}"),
            )
            .into();
        }
        if sub == "files" && extract_multipart_field(&bytes, ct_ref, "purpose").is_none() {
            return ApiError::invalid_param(
                "purpose",
                "purpose is required for /v1/files",
            )
            .into();
        }
        if sub == "images/edits"
            && extract_multipart_field(&bytes, ct_ref, "prompt").is_none()
        {
            return ApiError::invalid_param(
                "prompt",
                "prompt is required for /v1/images/edits",
            )
            .into();
        }
    }
    let bytes = if is_multipart {
        // Rewrite a routing-id model field to the provider-native id
        // on every multipart surface (transcriptions previously did
        // not rewrite at all, edits could not even parse). Only the
        // model part's value changes; file bytes are untouched.
        match model.as_deref() {
            Some(model) => match native_model_for(&state.parse_model(model), &provider) {
                Some(native) => match rewrite_multipart_field(&bytes, ct.as_deref(), "model", &native) {
                    Some(rewritten) => Bytes::from(rewritten),
                    None => bytes,
                },
                None => bytes,
            },
            None => bytes,
        }
    } else if ct.as_deref().is_some_and(|c| c.contains("json")) {
        // JSON raw routes (speech/tts/ocr): same native-model rewrite as
        // the JSON passthrough surfaces.
        match rewrite_json_model(&state, &bytes, &provider) {
            Some((rewritten, _, _)) => rewritten,
            None => bytes,
        }
    } else {
        bytes
    };
    // Multipart reserves the same capped estimate as JSON: reserving
    // 0 made transcription/file/edit traffic invisible to TPM caps
    // until settlement.
    let est = est_json_tokens(&bytes);
    let (label, routed) = match &model {
        Some(m) => {
            let routed = native_model_for(&state.parse_model(m), &provider)
                .map(|native| format!("{provider}/{native}"))
                .or_else(|| Some(format!("{provider}/{m}")));
            (m.clone(), routed)
        }
        None => (
            format!("{provider}/{sub}"),
            Some(format!("{provider}/{sub}")),
        ),
    };
    let ctx = PassthroughCtx::new(&state, &headers, label, routed, sub, est);
    let response = forward_single_provider(state, provider, sub, bytes, ct, method, ctx).await;
    match redaction {
        Some(outcome) => crate::server::secret_redaction::restore_response(response, outcome),
        None => response,
    }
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
raw_passthrough_handler!(passthrough_images_edits, "images/edits");
raw_passthrough_handler!(passthrough_images_variations, "images/variations");
raw_passthrough_handler!(passthrough_uploads_create, "uploads");
raw_passthrough_handler!(passthrough_images_upscale, "images/upscale");
raw_passthrough_handler!(passthrough_videos, "videos");
raw_passthrough_handler!(passthrough_videos_generations, "videos/generations");
raw_passthrough_handler!(passthrough_music_generations, "music/generations");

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
    uri: axum::http::Uri,
) -> axum::response::Response {
    passthrough_provider_path(
        state,
        headers,
        "batches".into(),
        reqwest::Method::GET,
        uri.query().map(str::to_string),
    )
    .await
}

pub async fn passthrough_batches_get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(batch_id): Path<String>,
    uri: axum::http::Uri,
) -> axum::response::Response {
    match valid_resource_id(&batch_id) {
        Some(id) => {
            passthrough_provider_path(
                state,
                headers,
                format!("batches/{id}"),
                reqwest::Method::GET,
                uri.query().map(str::to_string),
            )
            .await
        }
        None => ApiError::invalid_param("batch_id", "batch id must be a single path segment")
            .into_response(),
    }
}

/// Provider-header passthrough for model-less resources (files,
/// batches): list/get/delete/content/cancel. These used to 404/405
/// locally while create worked, making the batch API unusable end to
/// end. Query strings are forwarded; ids must be one path segment.
async fn passthrough_provider_path(
    state: Arc<AppState>,
    headers: HeaderMap,
    sub: String,
    method: reqwest::Method,
    query: Option<String>,
) -> axum::response::Response {
    passthrough_provider_path_body(state, headers, sub, method, query, Bytes::new(), None)
        .await
}

async fn passthrough_provider_path_body(
    state: Arc<AppState>,
    headers: HeaderMap,
    sub: String,
    method: reqwest::Method,
    query: Option<String>,
    body: Bytes,
    content_type: Option<String>,
) -> axum::response::Response {
    if let Err(e) = crate::server::auth::require(&state, &headers) {
        return e.into();
    }
    if let Some(e) = crate::server::auth::spend_limit_error(&state, &headers) {
        return e.into();
    }
    let provider = match headers
        .get("x-omniroute-provider")
        .and_then(|v| v.to_str().ok())
    {
        Some(p) => {
            let parsed = state.parse_model(p);
            parsed
                .provider
                .unwrap_or_else(|| state.resolve_provider_token(p))
        }
        None => match default_passthrough_provider(&state, &headers, &sub) {
            Some(provider) => provider,
            None => {
                return ApiError::invalid_param(
                    "x-omniroute-provider",
                    format!(
                        "/{sub} requires an x-omniroute-provider header: no single default provider is configured"
                    ),
                )
                .into_response()
            }
        },
    };
    if !scope_allows(&state, &headers, &provider, None) {
        return scope_denied_error(&state, &headers, &provider, &provider).into();
    }
    let full_sub = match query.filter(|q| !q.is_empty()) {
        Some(q) => format!("{sub}?{q}"),
        None => sub.clone(),
    };
    let est = est_json_tokens(&body);
    let ctx = PassthroughCtx::new(
        &state,
        &headers,
        format!("{provider}/{sub}"),
        Some(format!("{provider}/{sub}")),
        &sub,
        est,
    );
    // GET/list/content passthrough has no request body to mask, but
    // the upstream response can still carry secret-shaped text
    // (batch output, file metadata): output masking applies.
    let redaction = match crate::server::secret_redaction::output_mask_outcome(&state, &headers)
    {
        Ok(outcome) => outcome,
        Err(e) => return e.into(),
    };
    let response = forward_single_provider_owned(
        state,
        provider,
        full_sub,
        body,
        content_type,
        method,
        ctx,
    )
    .await;
    match redaction {
        Some(outcome) => crate::server::secret_redaction::restore_response(response, outcome),
        None => response,
    }
}

fn valid_resource_id(id: &str) -> Option<String> {
    let decoded = crate::percent_decode(id, false);
    if decoded.is_empty()
        || decoded.contains('/')
        || decoded.contains('\\')
        || decoded.contains('?')
        || decoded.contains('#')
        || decoded == "."
        || decoded == ".."
        || decoded.chars().any(|c| c.is_control())
    {
        None
    } else {
        // Re-encode for interpolation into the upstream URL: a decoded
        // space (or other reserved byte) must not ride raw in the path.
        let mut encoded = String::with_capacity(decoded.len());
        for byte in decoded.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                encoded.push(byte as char);
            } else {
                encoded.push_str(&format!("%{byte:02X}"));
            }
        }
        Some(encoded)
    }
}

pub async fn passthrough_files_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> axum::response::Response {
    passthrough_provider_path(
        state,
        headers,
        "files".into(),
        reqwest::Method::GET,
        uri.query().map(str::to_string),
    )
    .await
}

pub async fn passthrough_files_get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(file_id): Path<String>,
    uri: axum::http::Uri,
) -> axum::response::Response {
    match valid_resource_id(&file_id) {
        Some(id) => {
            passthrough_provider_path(
                state,
                headers,
                format!("files/{id}"),
                reqwest::Method::GET,
                uri.query().map(str::to_string),
            )
            .await
        }
        None => ApiError::invalid_param("file_id", "file id must be a single path segment")
            .into_response(),
    }
}

pub async fn passthrough_files_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(file_id): Path<String>,
    uri: axum::http::Uri,
) -> axum::response::Response {
    match valid_resource_id(&file_id) {
        Some(id) => {
            passthrough_provider_path(
                state,
                headers,
                format!("files/{id}"),
                reqwest::Method::DELETE,
                uri.query().map(str::to_string),
            )
            .await
        }
        None => ApiError::invalid_param("file_id", "file id must be a single path segment")
            .into_response(),
    }
}

pub async fn passthrough_files_content(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(file_id): Path<String>,
    uri: axum::http::Uri,
) -> axum::response::Response {
    match valid_resource_id(&file_id) {
        Some(id) => {
            passthrough_provider_path(
                state,
                headers,
                format!("files/{id}/content"),
                reqwest::Method::GET,
                uri.query().map(str::to_string),
            )
            .await
        }
        None => ApiError::invalid_param("file_id", "file id must be a single path segment")
            .into_response(),
    }
}

pub async fn passthrough_batches_cancel(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(batch_id): Path<String>,
    uri: axum::http::Uri,
) -> axum::response::Response {
    match valid_resource_id(&batch_id) {
        Some(id) => {
            passthrough_provider_path(
                state,
                headers,
                format!("batches/{id}/cancel"),
                reqwest::Method::POST,
                uri.query().map(str::to_string),
            )
            .await
        }
        None => ApiError::invalid_param("batch_id", "batch id must be a single path segment")
            .into_response(),
    }
}


/// Async video jobs: create existed with no way to poll/download.
pub async fn passthrough_videos_get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(video_id): Path<String>,
    uri: axum::http::Uri,
) -> axum::response::Response {
    match valid_resource_id(&video_id) {
        Some(id) => {
            passthrough_provider_path(
                state,
                headers,
                format!("videos/{id}"),
                reqwest::Method::GET,
                uri.query().map(str::to_string),
            )
            .await
        }
        None => ApiError::invalid_param("video_id", "video id must be a single path segment")
            .into_response(),
    }
}

pub async fn passthrough_videos_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(video_id): Path<String>,
    uri: axum::http::Uri,
) -> axum::response::Response {
    match valid_resource_id(&video_id) {
        Some(id) => {
            passthrough_provider_path(
                state,
                headers,
                format!("videos/{id}"),
                reqwest::Method::DELETE,
                uri.query().map(str::to_string),
            )
            .await
        }
        None => ApiError::invalid_param("video_id", "video id must be a single path segment")
            .into_response(),
    }
}

pub async fn passthrough_videos_content(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(video_id): Path<String>,
    uri: axum::http::Uri,
) -> axum::response::Response {
    match valid_resource_id(&video_id) {
        Some(id) => {
            passthrough_provider_path(
                state,
                headers,
                format!("videos/{id}/content"),
                reqwest::Method::GET,
                uri.query().map(str::to_string),
            )
            .await
        }
        None => ApiError::invalid_param("video_id", "video id must be a single path segment")
            .into_response(),
    }
}

/// Chunked uploads: parts/complete/cancel carry bodies, unlike the
/// model-less GET resources above.
macro_rules! upload_handler {
    ($fn_name:ident, $suffix:literal) => {
        pub async fn $fn_name(
            State(state): State<Arc<AppState>>,
            headers: HeaderMap,
            Path(upload_id): Path<String>,
            uri: axum::http::Uri,
            bytes: ApiBytes,
        ) -> axum::response::Response {
            match valid_resource_id(&upload_id) {
                Some(id) => {
                    let ct = headers
                        .get(axum::http::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    passthrough_provider_path_body(
                        state,
                        headers,
                        format!("uploads/{id}/{}", $suffix),
                        reqwest::Method::POST,
                        uri.query().map(str::to_string),
                        bytes.0,
                        ct,
                    )
                    .await
                }
                None => ApiError::invalid_param(
                    "upload_id",
                    "upload id must be a single path segment",
                )
                .into_response(),
            }
        }
    };
}

upload_handler!(passthrough_uploads_part, "parts");
upload_handler!(passthrough_uploads_complete, "complete");
upload_handler!(passthrough_uploads_cancel, "cancel");

/// Settles the quota permit and writes the request-log/history row when a
/// passthrough response stream ends (or is dropped by a disconnect).
/// Collects up to 256 KiB to read reported usage (embeddings etc.) without
/// buffering large binary responses.
struct PassthroughGuard {
    state: Arc<AppState>,
    ctx: PassthroughCtx,
    provider: String,
    circuit_key: String,
    retry_after: Option<std::time::Duration>,
    account: Option<String>,
    status: u16,
    permit: std::sync::Arc<crate::router::quota::Permit>,
    /// Head slice for usage parsing.
    collected: Vec<u8>,
    /// Tail slice: usage sits at the END of embeddings/images JSON,
    /// so head-only collection discarded exactly the large responses'
    /// usage. Head+tail bounds retention at 256KiB total.
    tail: Vec<u8>,
    truncated: bool,
    finished: bool,
    /// Stream reached EOF (vs dropped mid-download by a disconnect).
    completed: bool,
}

const GUARD_HEAD_BYTES: usize = 128 * 1024;
const GUARD_TAIL_BYTES: usize = 128 * 1024;

impl PassthroughGuard {
    fn observe(&mut self, chunk: &[u8]) {
        if self.collected.len() < GUARD_HEAD_BYTES {
            let take = (GUARD_HEAD_BYTES - self.collected.len()).min(chunk.len());
            self.collected.extend_from_slice(&chunk[..take]);
            if take < chunk.len() {
                self.truncated = true;
            }
        } else {
            self.truncated = true;
        }
        // Rolling tail, partial chunk included.
        if chunk.len() >= GUARD_TAIL_BYTES {
            self.tail.clear();
            self.tail
                .extend_from_slice(&chunk[chunk.len() - GUARD_TAIL_BYTES..]);
        } else {
            self.tail.extend_from_slice(chunk);
            if self.tail.len() > GUARD_TAIL_BYTES {
                let excess = self.tail.len() - GUARD_TAIL_BYTES;
                self.tail.drain(..excess);
            }
        }
    }

    fn usage(&self) -> crate::state::TokenUsage {
        if !self.truncated {
            return serde_json::from_slice::<Value>(&self.collected)
                .map(|v| crate::state::usage_from_value(&v))
                .unwrap_or_default();
        }
        // Truncated: scan the tail for a usage/meta object (also
        // covers TTS SSE usage events) and parse just that object.
        for key in ["\"usage\"", "\"meta\""] {
            if let Some(value) = extract_json_object_after(&self.tail, key) {
                let wrapped = if key == "\"usage\"" {
                    serde_json::json!({ "usage": value })
                } else {
                    serde_json::json!({ "meta": value })
                };
                let usage = crate::state::usage_from_value(&wrapped);
                if !usage.is_zero() {
                    return usage;
                }
            }
        }
        crate::state::TokenUsage::default()
    }

    fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        // Dropped mid-download with a success status: the client
        // left, the provider did not fail. Log 499 and record no
        // circuit verdict either way (previously logged as the
        // upstream's 200 with circuit success).
        let client_abort = !self.completed && self.status < 400;
        if client_abort {
            self.status = 499;
        }
        // Passthrough verdicts feed the same circuit store as chat:
        // a 429 cools this account, a success clears it.
        if self.status < 400 {
            self.state
                .circuits
                .record_success_since(&self.circuit_key, Some(self.ctx.started));
        } else if matches!(self.status, 401 | 402 | 403 | 408 | 409 | 429 | 500..=599) {
            // 5xx on one aux surface/model must not park the account's
            // healthy chat models behind the provider gate.
            let kind = crate::errors::FailureKind::from_status(self.status);
            if matches!(kind, crate::errors::FailureKind::Server) {
                self.state.circuits.record_account_model_failure_with_retry_after(
                    &self.provider,
                    &self.ctx.model,
                    &self.circuit_key,
                    kind,
                    false,
                    self.retry_after,
                );
            } else {
                self.state.circuits.record_failure_with_retry_after(
                    &self.circuit_key,
                    kind,
                    false,
                    crate::registry::AuthType::ApiKey,
                    self.retry_after,
                );
            }
        }
        let usage = self.usage();
        if self.status < 400 || client_abort {
            if usage.is_zero() {
                // No reported usage: settle the admission estimate so
                // token budgets are not bypassed by silent providers.
                self.permit.release(self.ctx.est_tokens, 0);
                self.ctx.log(
                    &self.state,
                    Some(&self.provider),
                    self.account.clone(),
                    self.status,
                    crate::state::TokenUsage::default(),
                );
            } else {
                self.permit.release(usage.prompt, usage.completion);
                self.ctx.log(
                    &self.state,
                    Some(&self.provider),
                    self.account.clone(),
                    self.status,
                    usage,
                );
            }
        } else {
            self.permit.release(0, 0);
            // A failed aux call billed nothing: logging the admission
            // estimate as prompt charged the key's spend budget at
            // catalog prices for a 429/500.
            self.ctx.log(
                &self.state,
                Some(&self.provider),
                self.account.clone(),
                self.status,
                crate::state::TokenUsage::default(),
            );
        }
    }
}

impl Drop for PassthroughGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Find `"key": { ... }` in a byte slice and parse the balanced
/// object. String-aware so braces inside strings do not unbalance it.
fn extract_json_object_after(bytes: &[u8], key: &str) -> Option<Value> {
    let text = String::from_utf8_lossy(bytes);
    let mut search_from = 0usize;
    while let Some(rel) = text[search_from..].find(key) {
        let after_key = search_from + rel + key.len();
        let rest = text[after_key..].trim_start();
        if let Some(rest) = rest.strip_prefix(':') {
            let rest = rest.trim_start();
            if rest.starts_with('{') {
                let mut depth = 0i32;
                let mut in_string = false;
                let mut escaped = false;
                for (i, ch) in rest.char_indices() {
                    if in_string {
                        if escaped {
                            escaped = false;
                        } else if ch == '\\' {
                            escaped = true;
                        } else if ch == '"' {
                            in_string = false;
                        }
                        continue;
                    }
                    match ch {
                        '"' => in_string = true,
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                if let Ok(value) =
                                    serde_json::from_str::<Value>(&rest[..=i])
                                {
                                    return Some(value);
                                }
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        search_from = after_key;
    }
    None
}

async fn forward_single_provider_owned(
    state: Arc<AppState>,
    provider: String,
    sub: String,
    bytes: Bytes,
    content_type: Option<String>,
    method: reqwest::Method,
    ctx: PassthroughCtx,
) -> axum::response::Response {
    forward_passthrough_attempt(
        state,
        provider,
        sub,
        bytes,
        content_type,
        method,
        ctx,
        Vec::new(),
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn forward_passthrough_attempt(
    state: Arc<AppState>,
    provider: String,
    sub: String,
    bytes: Bytes,
    content_type: Option<String>,
    method: reqwest::Method,
    ctx: PassthroughCtx,
    exclude: Vec<String>,
    // BLOCK7: quota 429 a sibling already answered in this
    // replay chain; local terminal reasons below return it
    // instead of discarding it.
    prior_quota: Option<PriorQuota>,
) -> axum::response::Response {
    let mut ctx = ctx;
    if ctx.routed_model.is_none() {
        ctx.routed_model = Some(format!("{provider}/{sub}"));
    }
    // Replay safety: sibling failover after a response was received
    // duplicates non-idempotent creates (files/batches/images) when
    // the upstream processed then 500'd. Idempotent methods (and
    // cancel) may always replay; creates only on pre-processing
    // rejections (auth/billing/rate-limit) or connect-phase errors.
    let idempotent = matches!(
        method,
        reqwest::Method::GET
            | reqwest::Method::DELETE
            | reqwest::Method::HEAD
            | reqwest::Method::PUT
    ) || sub.ends_with("/cancel");
    let Some(entry) = state.registry.get(&provider) else {
        if let Some(prior) = &prior_quota {
            ctx.log(&state, Some(&provider), None, prior.status, Default::default());
            return prior_quota_response(prior, None);
        }
        ctx.log(&state, Some(&provider), None, 404, Default::default());
        return ApiError::unknown_provider(404, &provider).into_response();
    };
    // Pair credential, base URL, proxy and quota account on ONE connection.
    // The old path took the key/base from the provider overlay (last
    // connection written at boot) and the proxy/connection id from the
    // first connection, so one account's key could leave through another
    // account's pinned exit. Selection: first enabled connection carrying
    // a usable credential (key or OAuth); else the config/env credential;
    // else the first enabled connection (keyless provider) so its
    // proxy/base still apply. The config/env branch has no credential
    // connection, but the first enabled connection still owns the exit:
    // an operator-pinned `proxy_url` must not silently drop to a direct
    // dial just because the key came from config.
    let conns: Vec<_> = state
        .provider_connections
        .all_unmasked()
        .into_iter()
        .filter(|c| c.enabled && c.provider == provider)
        .collect();
    let credential_conns: Vec<_> = conns
        .iter()
        .filter(|c| !exclude.contains(&c.id))
        .filter(|c| {
            c.api_key
                .as_deref()
                .is_some_and(crate::config::is_usable_api_key)
                || crate::oauth::has_oauth_credential(c)
        })
        .collect();
    let credential_conn = credential_conns
        .iter()
        .find(|c| {
            state
                .circuits
                .cooldown_remaining_ms(&format!("{}#{}", provider, c.id))
                <= 0
        })
        .copied()
        .or_else(|| credential_conns.first().copied());
    let sibling_exists = credential_conns.len() > 1;
    let config_key = state.config.api_key_for(&provider);
    let (passthrough_conn, api_key, base) = if let Some(conn) = credential_conn {
        let base = conn
            .base_url
            .clone()
            .filter(|b| !b.trim().is_empty())
            .map(|b| crate::opencode_free::normalize_base(&provider, &b).unwrap_or(b))
            .or_else(|| state.config.base_url_for(&state.registry, &provider));
        (
            Some(conn.clone()),
            conn.api_key
                .clone()
                .filter(|k| crate::config::is_usable_api_key(k)),
            base,
        )
    } else if config_key.is_some() {
        (
            None,
            config_key,
            state.config.base_url_for(&state.registry, &provider),
        )
    } else if let Some(conn) = conns.first() {
        let base = conn
            .base_url
            .clone()
            .filter(|b| !b.trim().is_empty())
            .map(|b| crate::opencode_free::normalize_base(&provider, &b).unwrap_or(b))
            .or_else(|| state.config.base_url_for(&state.registry, &provider));
        (Some(conn.clone()), None, base)
    } else {
        (None, None, state.config.base_url_for(&state.registry, &provider))
    };
    let Some(base) = base else {
        if let Some(prior) = &prior_quota {
            ctx.log(&state, Some(&provider), None, prior.status, Default::default());
            return prior_quota_response(prior, None);
        }
        ctx.log(&state, Some(&provider), None, 500, Default::default());
        return ApiError::new(
            500,
            format!("no upstream configured for provider '{provider}'"),
        )
        .into_response();
    };
    // Cloudflare's template base is filled from the connection's
    // account id on this lane too (chat/models already do); without
    // one there is no dialable base, only literal braces.
    let base = if crate::registry::is_cloudflare_ai(&provider) {
        match crate::registry::cloudflare_ai_base(
            Some(&base),
            passthrough_conn.as_ref().and_then(|c| c.account_id.as_deref()),
        ) {
            Some(resolved) => resolved,
            None => {
                if let Some(prior) = &prior_quota {
                    ctx.log(&state, Some(&provider), None, prior.status, Default::default());
                    return prior_quota_response(prior, None);
                }
                ctx.log(&state, Some(&provider), None, 500, Default::default());
                return ApiError::new(
                    500,
                    format!("provider '{provider}' needs an account id: set the connection account id or a base URL containing /accounts/<id>/"),
                )
                .into_response();
            }
        }
    } else {
        base
    };
    // Placeholder templates and non-chat providers have no aux
    // surface: dialing `{account}` verbatim, or inventing
    // `chatgpt.com/backend-api/codex/embeddings` /
    // `api.tavily.com/v1/embeddings` with the account's credential,
    // is a guaranteed nonsense call against the operator's key.
    if base.contains('{') || base.contains('}') {
        if let Some(prior) = &prior_quota {
            ctx.log(&state, Some(&provider), None, prior.status, Default::default());
            return prior_quota_response(prior, None);
        }
        ctx.log(&state, Some(&provider), None, 500, Default::default());
        return ApiError::new(
            500,
            format!("provider '{provider}' base URL still contains a placeholder ({base}); set the connection's real base URL"),
        )
        .into_response();
    }
    // Search-kind providers keep their native search surface (the
    // legacy query-less passthrough); every other aux surface is
    // nonsense for them.
    if (crate::search::SearchKind::for_provider(&provider).is_some() && sub != "search")
        || crate::oauth::is_subscription_provider(&provider)
    {
        if let Some(prior) = &prior_quota {
            ctx.log(&state, Some(&provider), None, prior.status, Default::default());
            return prior_quota_response(prior, None);
        }
        ctx.log(&state, Some(&provider), None, 400, Default::default());
        return ApiError::unsupported_param(&sub, "non-chat provider").into_response();
    }
    // Anthropic/Gemini-native providers have no OpenAI aux surface;
    // dialing {base}/embeddings there is a guaranteed nonsense 404
    // against the account. Refuse locally, naming the surface.
    let gemini_embeddings = entry.format == crate::registry::ProviderFormat::Gemini
        && (sub == "embeddings"
            || (sub.starts_with("models/")
                && (sub.contains(":embedContent")
                    || sub.contains(":batchEmbedContents"))));
    if matches!(entry.format, crate::registry::ProviderFormat::Claude | crate::registry::ProviderFormat::Gemini)
        && !sub.starts_with("batches")
        && !sub.starts_with("messages/batches")
        && !sub.starts_with("files")
        && !gemini_embeddings
    {
        if let Some(prior) = &prior_quota {
            ctx.log(&state, Some(&provider), None, prior.status, Default::default());
            return prior_quota_response(prior, None);
        }
        ctx.log(&state, Some(&provider), None, 400, Default::default());
        let mut error = ApiError::unsupported_param(&sub, entry.format.as_str());
        error.message = format!(
            "'/v1/{sub}' is not supported on the {} lane; choose a provider that offers it",
            entry.format.as_str()
        );
        return error.into_response();
    }
    // Wire-shape translation for the two native aux surfaces that do
    // exist: Anthropic batches live under /messages/batches, Gemini
    // embeddings under models/{model}:embedContent. Both transforms
    // are idempotent so sibling replay re-enters safely.
    let mut sub = sub;
    let mut bytes = bytes;
    let mut gemini_embedding_model: Option<(String, bool)> = None;
    if entry.format == crate::registry::Format::Claude
        && (sub == "batches" || sub.starts_with("batches/"))
    {
        sub = format!("messages/{sub}");
    }
    if gemini_embeddings && sub != "embeddings" {
        // Sibling replay of an already-transformed request.
        let batch = sub.contains(":batchEmbedContents");
        let model = sub
            .trim_start_matches("models/")
            .split(':')
            .next()
            .unwrap_or("")
            .to_string();
        gemini_embedding_model = Some((model, batch));
    } else if gemini_embeddings {
        match gemini_embedding_transform(&bytes) {
            Ok((new_sub, new_bytes, model, batch)) => {
                sub = new_sub;
                bytes = new_bytes;
                gemini_embedding_model = Some((model, batch));
            }
            Err(e) => {
                if let Some(prior) = &prior_quota {
                    ctx.log(&state, Some(&provider), None, prior.status, Default::default());
                    return prior_quota_response(prior, None);
                }
                ctx.log(&state, Some(&provider), None, e.status, Default::default());
                return e.into_response();
            }
        }
    }
    // Never dial a public provider keyless: a bare aux model resolving
    // to an unconfigured provider must 404 locally, not hit the real
    // API with no credential.
    let has_oauth = passthrough_conn
        .as_ref()
        .is_some_and(|c| crate::oauth::has_oauth_credential(c));
    if api_key.is_none()
        && !has_oauth
        && entry.auth_type == crate::registry::AuthType::ApiKey
        && !entry.is_local
    {
        if let Some(prior) = &prior_quota {
            ctx.log(&state, Some(&provider), None, prior.status, Default::default());
            return prior_quota_response(prior, None);
        }
        ctx.log(&state, Some(&provider), None, 404, Default::default());
        return ApiError::new(
            404,
            format!("provider '{provider}' is not configured (no credential); add a connection for it first"),
        )
        .into_response();
    }
    let url = aux_url(&base, &sub);
    let mut headers_v = auth_headers_for(&entry, api_key.as_deref());
    // Preserve the client's content-type when it is not plain JSON
    // (multipart audio/files).
    if let Some(ct) = &content_type {
        headers_v.retain(|(k, _)| k != "content-type");
        headers_v.push(("content-type".into(), ct.clone()));
    }
    for (name, value) in &ctx.forward_headers {
        if !headers_v
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(name))
        {
            headers_v.push((name.clone(), value.clone()));
        }
    }
    let body = if bytes.is_empty() { None } else { Some(bytes) };

    // Exit owner: the paired credential connection, or — config/env
    // credential — the first enabled connection, whose pinned proxy and
    // egress assignment still apply. Quota/account/OAuth below stay on
    // the credential connection (provider id when config-sourced).
    let egress_conn = passthrough_conn
        .clone()
        .or_else(|| conns.first().cloned());
    let pinned_proxy = egress_conn
        .as_ref()
        .and_then(|c| c.proxy_url.as_deref())
        .map(str::to_string);
    let egress_conn_id = egress_conn
        .as_ref()
        .map(|c| c.id.clone())
        .unwrap_or_default();
    let conn_id = passthrough_conn
        .as_ref()
        .map(|c| c.id.clone())
        .unwrap_or_default();
    let account_label = passthrough_conn.as_ref().map(|c| {
        if c.name.is_empty() {
            c.id.clone()
        } else {
            c.name.clone()
        }
    });
    // Quota admission on the paired account, before any upstream call
    // (OAuth refresh included).
    let quota_key = if conn_id.is_empty() {
        provider.clone()
    } else {
        conn_id.clone()
    };
    let permit = match admit_passthrough(&state, &provider, &quota_key, ctx.est_tokens) {
        Ok(permit) => permit,
        Err((retry_after_ms, limit, _quota_exhausted)) => {
            ctx.log(
                &state,
                Some(&provider),
                account_label,
                prior_quota.as_ref().map(|prior| prior.status).unwrap_or(429),
                Default::default(),
            );
            // BLOCK7: B exhausted/saturated locally; A's quota
            // verdict names the terminal, earliest wait wins.
            if let Some(prior) = &prior_quota {
                return prior_quota_response(prior, Some(retry_after_ms));
            }
            return quota_denied_response(retry_after_ms, limit, retry_after_ms);
        }
    };

    // A paired connection authenticated by generic OAuth and no API key:
    // the access token is the credential, refreshed before expiry by the
    // same single-flight path subscription accounts use.
    if api_key.is_none() {
        if let Some(conn) = &passthrough_conn {
            if crate::oauth::has_oauth_credential(conn) {
                match state.oauth.credentials(&state, &conn.id, None).await {
                    Ok(creds) => {
                        if let Some(token) = creds
                            .access_token
                            .as_deref()
                            .filter(|t| !t.trim().is_empty())
                        {
                            headers_v.retain(|(k, _)| {
                                !crate::upstream::executor::is_auth_header_name(k)
                            });
                            crate::upstream::executor::push_auth_header(
                                &mut headers_v,
                                entry.auth_header,
                                Some(token),
                            );
                        }
                    }
                    Err(e) => {
                        permit.release(0, 0);
                        if let Some(prior) = &prior_quota {
                            ctx.log(&state, Some(&provider), account_label.clone(), prior.status, Default::default());
                            return prior_quota_response(prior, None);
                        }
                        ctx.log(&state, Some(&provider), account_label, e.status, Default::default());
                        return e.into_response();
                    }
                }
            }
        }
    }

    let (exit, headers_v) = match state.exit_for_egress(
        &provider,
        &egress_conn_id,
        pinned_proxy.as_deref(),
        &url,
        None,
        headers_v,
    ) {
        Ok(v) => v,
        // Fail closed, exactly like the chat path: a pinned proxy that cannot
        // be dialled must not silently fall back to this host's real IP.
        Err(e) => {
            permit.release(0, 0);
            if let Some(prior) = &prior_quota {
                ctx.log(&state, Some(&provider), account_label.clone(), prior.status, Default::default());
                return prior_quota_response(prior, None);
            }
            ctx.log(&state, Some(&provider), account_label, e.status, Default::default());
            return e.into_response();
        }
    };

    // Race time-to-headers only; the reqwest total timeout capped
    // aux downloads/TTS/file-content at the request timeout however
    // healthy the flow. Body idle is bounded in the guard stream.
    let header_budget =
        std::time::Duration::from_millis(state.request_timeout_for(&conn_id).max(1));
    let dispatch = state.upstream.execute_via(
        exit,
        &url,
        method.clone(),
        headers_v,
        body.clone(),
        0,
    );
    let dispatched = match tokio::time::timeout(header_budget, dispatch).await {
        Ok(r) => r,
        Err(_) => Err(crate::upstream::executor::UpstreamError::Transport(
            "upstream headers timed out".to_string(),
        )),
    };
    match dispatched {
        Ok(r) => {
            let status = r.status();
            let retry_after = r
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| {
                    crate::router::ratelimit::parse_retry_after(
                        v,
                        crate::router::quota::now_ms(),
                    )
                })
                .map(std::time::Duration::from_millis);
            let circuit_key = if conn_id.is_empty() {
                provider.clone()
            } else {
                format!("{provider}#{conn_id}")
            };
            let replayable_status = idempotent
                || matches!(status.as_u16(), 401 | 402 | 403 | 429);
            if sibling_exists
                && replayable_status
                && matches!(status.as_u16(), 401 | 402 | 403 | 408 | 409 | 429 | 500..=599)
            {
                state.circuits.record_failure_with_retry_after(
                    &circuit_key,
                    crate::errors::FailureKind::from_status(status.as_u16()),
                    false,
                    crate::registry::AuthType::ApiKey,
                    retry_after,
                );
                permit.release(0, 0);
                let mut exclude = exclude;
                exclude.push(conn_id.clone());
                // BLOCK7/8: carry A's quota verdict (429, 402,
                // quota-classified 403) into the sibling attempt;
                // B's local terminal must not erase it. The 403
                // body is read capped here — it is discarded on
                // replay either way — to tell quota from a bare
                // permission refusal.
                let body_text = if status.as_u16() == 403 {
                    r.text_capped(64 * 1024).await.unwrap_or_default()
                } else {
                    String::new()
                };
                let prior_quota = if passthrough_quota_verdict(status.as_u16(), &body_text) {
                    Some(merge_prior_quota(
                        prior_quota,
                        &provider,
                        status.as_u16(),
                        retry_after,
                    ))
                } else {
                    prior_quota
                };
                return Box::pin(forward_passthrough_attempt(
                    state,
                    provider,
                    sub,
                    body.clone().unwrap_or_default(),
                    content_type,
                    method,
                    ctx,
                    exclude,
                    prior_quota,
                ))
                .await;
            }
            let ct = r
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_string();
            // Response fidelity: Retry-After, request id, download
            // filename and rate-limit headers used to be stripped.
            let mut forward_response_headers: Vec<(String, String)> = r
                .headers()
                .iter()
                .filter(|(name, _)| {
                    let name = name.as_str();
                    matches!(
                        name,
                        "x-request-id"
                            | "content-disposition"
                            | "content-range"
                            | "accept-ranges"
                    ) || name.starts_with("x-ratelimit-")
                        || name.starts_with("ratelimit-")
                })
                .filter_map(|(name, value)| {
                    value
                        .to_str()
                        .ok()
                        .map(|v| (name.to_string(), v.to_string()))
                })
                .collect();
            if let Some(value) = passthrough_retry_after(status.as_u16(), retry_after) {
                forward_response_headers.push(("retry-after".to_string(), value));
            }
            if (gemini_embedding_model.is_some() || sub == "embeddings") && status.is_success() {
                    let idle = std::time::Duration::from_millis(
                        state.effective_timeouts().stream_idle_ms.max(1),
                    );
                    let collected = tokio::time::timeout(idle, r.bytes()).await;
                    let mut guard = PassthroughGuard {
                        state: state.clone(),
                        ctx,
                        provider: provider.clone(),
                        circuit_key,
                        retry_after,
                        account: account_label,
                        status: status.as_u16(),
                        permit,
                        collected: Vec::new(),
                        tail: Vec::new(),
                        truncated: false,
                        finished: false,
                        completed: true,
                    };
                    return match collected {
                        Ok(Ok(raw)) => {
                            guard.observe(&raw);
                            let parsed: Option<Value> =
                                serde_json::from_slice(&raw).ok();
                            let transformed = match (&gemini_embedding_model, &parsed) {
                                (Some((model, batch)), Some(v)) => {
                                    gemini_embedding_response(v, model, *batch)
                                }
                                (None, Some(v)) if valid_embeddings_response(v) => {
                                    Some(v.clone())
                                }
                                _ => None,
                            };
                            let Some(transformed) = transformed.filter(|v| {
                                valid_embeddings_response(v)
                            }) else {
                                guard.status = 502;
                                guard.finish();
                                let mut error = ApiError::new(
                                    502,
                                    "upstream returned an invalid embeddings response shape",
                                );
                                error.code = "upstream_invalid_response".to_string();
                                return error.into_response();
                            };
                            guard.finish();
                            let mut builder = axum::http::Response::builder()
                                .status(status)
                                .header("content-type", "application/json");
                            for (name, value) in forward_response_headers {
                                builder = builder.header(name, value);
                            }
                            builder
                                .body(axum::body::Body::from(transformed.to_string()))
                                .unwrap()
                        }
                        _ => {
                            guard.status = 502;
                            guard.finish();
                            ApiError::new(502, "upstream embeddings body read failed")
                                .into_response()
                        }
                    };
            }
            let guard = PassthroughGuard {
                state: state.clone(),
                ctx,
                provider: provider.clone(),
                circuit_key,
                retry_after,
                account: account_label,
                status: status.as_u16(),
                permit,
                collected: Vec::new(),
                tail: Vec::new(),
                truncated: false,
                finished: false,
                completed: false,
            };
            // Body idle bound: a stalled upstream must not hold the
            // permit/connection forever now that no total cap applies.
            let idle = std::time::Duration::from_millis(
                state.effective_timeouts().stream_idle_ms.max(1),
            );
            let stream = futures::stream::unfold(
                (r.bytes_stream(), guard),
                move |(mut stream, mut guard)| async move {
                    use futures::StreamExt;
                    match tokio::time::timeout(idle, stream.next()).await {
                        Ok(Some(Ok(chunk))) => {
                            guard.observe(&chunk);
                            Some((Ok(chunk), (stream, guard)))
                        }
                        Ok(Some(Err(e))) => {
                            guard.status = 502;
                            guard.completed = true;
                            guard.finish();
                            Some((Err(e), (stream, guard)))
                        }
                        Ok(None) => {
                            guard.completed = true;
                            guard.finish();
                            None
                        }
                        Err(_) => {
                            guard.status = 504;
                            guard.completed = true;
                            guard.finish();
                            Some((
                                Err(std::io::Error::new(
                                    std::io::ErrorKind::TimedOut,
                                    "upstream body idle timeout",
                                )),
                                (stream, guard),
                            ))
                        }
                    }
                },
            );
            let mut builder = axum::http::Response::builder()
                .status(status)
                .header("content-type", ct);
            for (name, value) in forward_response_headers {
                builder = builder.header(name, value);
            }
            builder
                .body(axum::body::Body::from_stream(stream))
                .unwrap()
        }
        Err(e) => {
            permit.release(0, 0);
            let circuit_key = if conn_id.is_empty() {
                provider.clone()
            } else {
                format!("{provider}#{conn_id}")
            };
            state.circuits.record_failure(
                &circuit_key,
                crate::errors::FailureKind::Network,
                false,
                crate::registry::AuthType::ApiKey,
            );
            if sibling_exists && (idempotent || e.is_connect_phase()) {
                let mut exclude = exclude;
                exclude.push(conn_id.clone());
                return Box::pin(forward_passthrough_attempt(
                    state,
                    provider,
                    sub,
                    body.clone().unwrap_or_default(),
                    content_type,
                    method,
                    ctx,
                    exclude,
                    prior_quota,
                ))
                .await;
            }
            // BLOCK9: B died in connect/egress transport — the
            // upstream never saw it, so A's proven quota
            // verdict (status + earliest Retry-After) is the
            // terminal, not B's 502. A dispatched transport
            // failure (request may have reached upstream)
            // still stands below.
            if e.is_connect_phase() {
                if let Some(prior) = &prior_quota {
                    ctx.log(
                        &state,
                        Some(&provider),
                        account_label,
                        prior.status,
                        Default::default(),
                    );
                    return prior_quota_response(prior, None);
                }
            }
            ctx.log(&state, Some(&provider), account_label, 502, Default::default());
            ApiError::network_error(&e).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn block5_search_terminal_429_always_carries_earliest_retry_after() {
        // Matrix: upstream signal, local denial sooner, neither,
        // and a non-429 verdict that must stay untouched.
        let with_signal = |ms: u64| {
            let mut error = super::ApiError::new(429, "search 429");
            error.rate_limit = Some(crate::router::ratelimit::RateLimitSignal {
                retry_after_ms: Some(ms),
                source: "retry-after".to_string(),
                ..Default::default()
            });
            error
        };
        for (last, quota_ms, expected) in [
            (Some(with_signal(120_000)), None, Some(120_000)),
            (Some(with_signal(120_000)), Some(5_000), Some(5_000)),
            (Some(super::ApiError::new(429, "bare")), Some(7_000), Some(7_000)),
            (Some(super::ApiError::new(429, "bare")), None, Some(1_000)),
            (Some(super::ApiError::new(500, "boom")), Some(5_000), None),
        ] {
            let error = super::search_terminal_error(last, false, quota_ms);
            assert_eq!(
                error.rate_limit.as_ref().and_then(|signal| signal.retry_after_ms),
                expected,
                "status {}",
                error.status
            );
            if error.status == 429 {
                let resp: axum::response::Response = error.into();
                assert_eq!(
                    resp.headers()
                        .get(axum::http::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok()),
                    expected.map(|ms| (ms.div_ceil(1000)).to_string()).as_deref(),
                );
            }
        }
        let held = super::search_terminal_error(None, true, None);
        assert_eq!(held.status, 503);
        // Denial folding matrix: true quota outranks Busy in
        // naming in either order; Retry-After is the earliest
        // freeing lane; Busy alone still names itself.
        for (denials, expected) in [
            (vec![(5_000, "in-flight", false), (60_000, "rpm", true)], (60_000, "rpm", true)),
            (vec![(60_000, "rpm", true), (5_000, "in-flight", false)], (60_000, "rpm", true)),
            (vec![(5_000, "in-flight", false)], (5_000, "in-flight", false)),
            (vec![(60_000, "rpm", true), (30_000, "tpd", true)], (30_000, "tpd", true)),
        ] {
            let mut slot = None;
            let mut signal = None;
            for denial in &denials {
                super::note_search_denial(&mut slot, &mut signal, *denial);
            }
            assert_eq!(slot, Some(expected));
            // Signal is the earliest freeing lane, busy included.
            let earliest = denials.iter().map(|d| d.0).min();
            assert_eq!(signal, earliest);
        }
        // Busy (in-flight) denial: still 429 + Retry-After, but
        // it is saturation, not quota exhaustion (admit kind
        // false, so the reserve stays locked).
        for limit in ["in-flight", "rpm"] {
            let resp = super::quota_denied_response(5_000, limit, 5_000);
            assert_eq!(resp.status(), 429);
            assert_eq!(
                resp.headers()
                    .get(axum::http::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok()),
                Some("5")
            );
        }
    }

    #[test]
    fn block6_search_earliest_wait_and_passthrough_zero_retry_after() {
        // Naming stays quota, but Retry-After must not over-wait
        // a busy sibling that frees sooner, in either order.
        for denials in [
            vec![(5_000, "in-flight", false), (60_000, "rpm", true)],
            vec![(60_000, "rpm", true), (5_000, "in-flight", false)],
        ] {
            let mut slot = None;
            let mut signal = None;
            for denial in denials {
                super::note_search_denial(&mut slot, &mut signal, denial);
            }
            assert_eq!(slot, Some((60_000, "rpm", true)), "quota names terminal");
            assert_eq!(signal, Some(5_000), "earliest freeing lane is the wait");
        }
        // Passthrough 429 with a 0/unknown wait still carries
        // Retry-After (floored to a beat), for quota and busy.
        assert_eq!(super::passthrough_retry_after(429, None).as_deref(), Some("1"));
        assert_eq!(
            super::passthrough_retry_after(429, Some(std::time::Duration::ZERO)).as_deref(),
            Some("1")
        );
        assert_eq!(
            super::passthrough_retry_after(429, Some(std::time::Duration::from_secs(30)))
                .as_deref(),
            Some("30")
        );
        assert_eq!(super::passthrough_retry_after(500, None), None);
        for limit in ["rpm", "in-flight", "quota"] {
            let resp = super::quota_denied_response(0, limit, 0);
            assert_eq!(resp.status(), 429);
            assert_eq!(
                resp.headers()
                    .get(axum::http::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok()),
                Some("1"),
                "{limit}"
            );
        }
    }

    #[test]
    fn block7_search_and_passthrough_quota_survives_terminal_reasons() {
        // Search lane: A dispatched quota 429 (Retry-After
        // 120s). B in {saturated, exhausted} folds as an
        // admission denial without touching last_error; B in
        // {no-credential/oauth, refresh} is a local error that
        // must not overwrite A; B=no-account/circuit leaves A
        // as the terminal verdict. Earliest wait wins.
        let quota_a = || {
            let mut error = super::ApiError::new(429, "search provider 'a' returned 429");
            error.rate_limit = Some(crate::router::ratelimit::RateLimitSignal {
                retry_after_ms: Some(120_000),
                source: "retry-after".to_string(),
                ..Default::default()
            });
            error
        };
        for (label, denial, expected_wait) in [
            ("saturated", Some((5_000, "in-flight", false)), 5_000),
            ("exhausted", Some((60_000, "rpm", true)), 60_000),
            ("no-account", None, 120_000),
            ("circuit", None, 120_000),
        ] {
            let mut slot = None;
            let mut signal = Some(120_000);
            if let Some(denial) = denial {
                super::note_search_denial(&mut slot, &mut signal, denial);
            }
            let error = super::search_terminal_error(Some(quota_a()), false, signal);
            assert_eq!(error.status, 429, "{label}");
            assert_eq!(
                error
                    .rate_limit
                    .as_ref()
                    .and_then(|signal| signal.retry_after_ms),
                Some(expected_wait),
                "{label}: earliest Retry-After survives"
            );
        }
        for label in ["no-credential", "oauth-refresh"] {
            let mut last_error = Some(quota_a());
            super::note_search_local_error(
                &mut last_error,
                super::ApiError::new(401, label),
            );
            let error = super::search_terminal_error(last_error, false, Some(120_000));
            assert_eq!(error.status, 429, "{label}: A stands over local B");
            assert_eq!(
                error
                    .rate_limit
                    .as_ref()
                    .and_then(|signal| signal.retry_after_ms),
                Some(120_000),
                "{label}"
            );
        }
        // Local error with nothing dispatched still stands.
        let mut last_error = None;
        super::note_search_local_error(
            &mut last_error,
            super::ApiError::new(401, "no credential"),
        );
        assert_eq!(last_error.map(|e| e.status), Some(401));

        // Passthrough lane: prior quota A (120s) outranks every
        // B local terminal; sooner B wait wins the header, and
        // a second quota sibling merges to the earliest wait.
        let prior = super::merge_prior_quota(
            None,
            "alpha",
            429,
            Some(std::time::Duration::from_secs(120)),
        );
        for (label, sooner, expected) in [
            ("saturated", Some(5_000), "5"),
            ("exhausted", Some(60_000), "60"),
            ("no-credential", None, "120"),
            ("no-account", None, "120"),
            ("circuit", None, "120"),
            ("oauth", None, "120"),
            ("egress", None, "120"),
        ] {
            let resp = super::prior_quota_response(&prior, sooner);
            assert_eq!(resp.status(), 429, "{label}");
            assert_eq!(
                resp.headers()
                    .get(axum::http::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok()),
                Some(expected),
                "{label}"
            );
        }
        let merged = super::merge_prior_quota(
            Some(prior),
            "alpha",
            429,
            Some(std::time::Duration::from_secs(30)),
        );
        assert_eq!(merged.retry_after_ms, Some(30_000));
        // Unknown wait floors to a beat, never headerless.
        let bare = super::merge_prior_quota(None, "alpha", 429, None);
        let resp = super::prior_quota_response(&bare, None);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("1")
        );
    }

    #[test]
    fn block8_passthrough_and_search_quota_verdict_matrix() {
        // Passthrough carry classification: 429/402 by status,
        // 403 only with a terminal-quota body, bare 403 never.
        for (status, body, expected) in [
            (429, "", true),
            (402, "", true),
            (402, "payment required", true),
            (403, r#"{"error":{"code":"insufficient_quota"}}"#, true),
            (403, r#"{"error":{"message":"credits exhausted"}}"#, true),
            (403, r#"{"error":{"message":"forbidden"}}"#, false),
            (403, "", false),
            (401, r#"{"error":{"code":"insufficient_quota"}}"#, false),
            (500, "quota exhausted", false),
        ] {
            assert_eq!(
                super::passthrough_quota_verdict(status, body),
                expected,
                "{status} {body}"
            );
        }
        // A 402/403 quota verdict keeps its own status over
        // every B local terminal, earliest Retry-After wins,
        // and a later sibling only shortens the wait.
        for status in [402u16, 403] {
            let prior = super::merge_prior_quota(
                None,
                "alpha",
                status,
                Some(std::time::Duration::from_secs(120)),
            );
            for label in ["oauth", "egress", "no-base", "unsupported", "saturated"] {
                let resp = super::prior_quota_response(&prior, None);
                assert_eq!(resp.status(), status, "{label}");
                assert_eq!(
                    resp.headers()
                        .get(axum::http::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok()),
                    Some("120"),
                    "{label}"
                );
            }
            let merged = super::merge_prior_quota(
                Some(prior),
                "beta",
                429,
                Some(std::time::Duration::from_secs(30)),
            );
            assert_eq!(merged.status, status, "earliest verdict stands");
            assert_eq!(merged.retry_after_ms, Some(30_000), "earliest wait wins");
        }
        // Search: a 402 quota verdict carries the earliest
        // Retry-After; a bare 403 promises no instant.
        let mut quota402 = super::ApiError::new(402, "search provider 'a' returned 402");
        quota402.rate_limit = Some(crate::router::ratelimit::RateLimitSignal {
            retry_after_ms: Some(120_000),
            source: "retry-after".to_string(),
            ..Default::default()
        });
        let error = super::search_terminal_error(Some(quota402), false, Some(30_000));
        assert_eq!(error.status, 402);
        assert_eq!(
            error.rate_limit.and_then(|s| s.retry_after_ms),
            Some(30_000)
        );
        let error = super::search_terminal_error(
            Some(super::ApiError::new(403, "forbidden")),
            false,
            None,
        );
        assert_eq!(error.status, 403);
        assert!(error.rate_limit.is_none());
    }

    #[test]
    fn block9_search_403_quota_carried_and_connect_b_preserves_quota_a() {
        // Search 403 classification: quota body carries,
        // bare 403 stays permission (no quota flag, no wait).
        for (body, expected) in [
            (r#"{"error":{"code":"insufficient_quota"}}"#, true),
            (r#"{"error":{"message":"credits exhausted"}}"#, true),
            (r#"{"error":{"message":"forbidden"}}"#, false),
            ("", false),
        ] {
            assert_eq!(super::passthrough_quota_verdict(403, body), expected, "{body}");
        }
        // Carried 403: quota_seen unlocks the reserve, the
        // earliest Retry-After wins in either order, and the
        // terminal keeps 403 with that wait.
        for (prior_ms, signal_ms, expected_ms) in [
            (Some(30_000u64), Some(120_000u64), 30_000u64),
            (Some(120_000), Some(30_000), 30_000),
            (None, Some(120_000), 120_000),
        ] {
            let mut quota_seen = false;
            let mut quota_retry_after_ms = prior_ms;
            let mut error =
                super::ApiError::new(403, "search provider 'a' returned 403");
            super::note_search_quota_verdict(
                &mut quota_seen,
                &mut quota_retry_after_ms,
                &mut error,
                signal_ms,
            );
            assert!(quota_seen, "quota 403 unlocks the reserve");
            assert_eq!(quota_retry_after_ms, Some(expected_ms));
            let terminal =
                super::search_terminal_error(Some(error), false, quota_retry_after_ms);
            assert_eq!(terminal.status, 403);
            assert_eq!(
                terminal.rate_limit.and_then(|s| s.retry_after_ms),
                Some(expected_ms),
                "earliest wait carried"
            );
        }
        // Quota 403 with no known wait: still quota, promises
        // no instant.
        let mut quota_seen = false;
        let mut quota_retry_after_ms = None;
        let mut error = super::ApiError::new(403, "search provider 'a' returned 403");
        super::note_search_quota_verdict(
            &mut quota_seen,
            &mut quota_retry_after_ms,
            &mut error,
            None,
        );
        assert!(quota_seen);
        assert!(error.rate_limit.is_none());
        // Connect/egress B (local-class) never overwrites
        // search quota A (429 or carried 403).
        for status in [429u16, 403] {
            let mut quota_a =
                super::ApiError::new(status, format!("search provider 'a' returned {status}"));
            quota_a.rate_limit = Some(crate::router::ratelimit::RateLimitSignal {
                retry_after_ms: Some(120_000),
                source: "retry-after".to_string(),
                ..Default::default()
            });
            for code in [
                crate::upstream::executor::CONNECT_PHASE_CODE,
                crate::upstream::egress::EGRESS_ERROR_CODE,
                "egress_throttle",
            ] {
                let mut last_error = Some(quota_a.clone());
                let mut transport = super::ApiError::new(502, "transport");
                transport.code = code.to_string();
                super::note_search_local_error(&mut last_error, transport);
                let terminal =
                    super::search_terminal_error(last_error, false, Some(120_000));
                assert_eq!(terminal.status, status, "{code}: A stands");
                assert_eq!(
                    terminal.rate_limit.and_then(|s| s.retry_after_ms),
                    Some(120_000),
                    "{code}"
                );
            }
        }
        // Passthrough: prior quota A outranks a terminal
        // connect/egress B, keeping A's status and wait.
        for status in [429u16, 402, 403] {
            let prior = super::merge_prior_quota(
                None,
                "alpha",
                status,
                Some(std::time::Duration::from_secs(120)),
            );
            let resp = super::prior_quota_response(&prior, None);
            assert_eq!(resp.status(), status);
            assert_eq!(
                resp.headers()
                    .get(axum::http::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok()),
                Some("120")
            );
        }
    }

    #[test]
    fn valid_resource_id_never_panics_on_multibyte_after_percent() {
        assert!(super::valid_resource_id("%a\u{e9}").is_some());
        assert!(super::valid_resource_id("%\u{e9}x").is_some());
        assert_eq!(super::valid_resource_id("a%2Fb"), None);
    }

    #[test]
    fn moderations_accepts_multimodal_input() {
        assert!(super::validate_aux_body(
            "moderations",
            &serde_json::json!({"input": [
                {"type": "text", "text": "hello"},
                {"type": "image_url", "image_url": {"url": "https://example.com/x.png"}}
            ]})
        )
        .is_ok());
        assert!(super::validate_aux_body(
            "moderations",
            &serde_json::json!({"input": [{"type": "image_url", "image_url": {}}]})
        )
        .is_err());
    }

    #[test]
    fn embeddings_shape_validation_rejects_chat_completion() {
        assert!(super::valid_embeddings_response(&serde_json::json!({
            "object": "list",
            "data": [{"object": "embedding", "index": 0, "embedding": [0.1, 0.2]}]
        })));
        assert!(super::valid_embeddings_response(&serde_json::json!({
            "data": [{"index": 0, "embedding": "aGVsbG8="}]
        })));
        assert!(!super::valid_embeddings_response(&serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": "hi"}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1}
        })));
        assert!(!super::valid_embeddings_response(&serde_json::json!({
            "data": []
        })));
        assert!(!super::valid_embeddings_response(&serde_json::json!({
            "data": [{"index": 0, "embedding": []}]
        })));
    }
    use super::{
        admit_search_candidates, aux_url, extract_json_object_after, extract_multipart_model,
        mask_multipart_text_fields, search_candidate_matches_provider, SearchCandidate,
        gemini_embedding_response, gemini_embedding_transform, multipart_field_count,
        multipart_has_field, native_model_for, rewrite_multipart_field,
        search_combo_candidates, validate_aux_body, Value,
    };
    use serde_json::json;

    fn search_candidate(provider: &str) -> SearchCandidate {
        SearchCandidate {
            provider: provider.to_string(),
            kind: crate::search::SearchKind::Tavily,
            base_url: "https://api.tavily.com".into(),
            api_key: Some("k".into()),
            connection_id: format!("{provider}-conn"),
            proxy_url: None,
            oauth_connection: None,
            quota_only: false,
        }
    }

    #[test]
    fn search_kind_tag_does_not_widen_provider_scope() {
        // Custom `alpha` tagged searchProvider=tavily: a key allowed
        // only `tavily` must not spend alpha's credential via
        // search/auto, and alpha must not answer to `tavily`.
        let dir = tempfile::tempdir().unwrap();
        let state = std::sync::Arc::new(crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let entry = state
            .api_keys
            .try_create_scoped(
                "scoped", "default", None, vec![], vec![],
                vec!["tavily".into()], false, false, false, None, None, false, None,
            )
            .unwrap();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", entry.key).parse().unwrap(),
        );
        let alpha = search_candidate("alpha");
        assert!(!search_candidate_matches_provider(&alpha, "tavily"));
        assert!(search_candidate_matches_provider(
            &search_candidate("tavily-search"),
            "tavily"
        ));
        // Deny-whole: one member outside the provider list refuses
        // the whole route, never narrows to the allowed member.
        assert!(admit_search_candidates(
            &state,
            &headers,
            vec![alpha, search_candidate("tavily-search")],
            true,
            "search/auto",
        )
        .is_err());
        // Combo/scoped admission accepts either identity spelling.
        assert_eq!(
            admit_search_candidates(
                &state,
                &headers,
                vec![search_candidate("tavily-search")],
                false,
                "tavily/search",
            )
            .unwrap()
            .len(),
            1
        );
        // A mismatched explicit kind does not create an Exa identity.
        let mut mismatched = search_candidate("tavily-search");
        mismatched.kind = crate::search::SearchKind::Exa;
        assert!(!search_candidate_matches_provider(&mismatched, "exa"));
        assert!(search_candidate_matches_provider(&mismatched, "tavily-search"));
        // Alpha alone: refused, not admitted via its kind.
        assert!(admit_search_candidates(
            &state,
            &headers,
            vec![search_candidate("alpha")],
            true,
            "search/auto",
        )
        .is_err());
    }

    #[test]
    fn multipart_text_fields_mask_and_file_bytes_survive() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        );
        let mut config = crate::server::secret_redaction::SecretRedactionConfig {
            enabled: true,
            ..Default::default()
        };
        config.mode = "vault".into();
        state.secret_redaction.replace(config).unwrap();
        let secret = format!("{}-{}-{}", "sk-ant", "api03", "multipartleakvalue1234567890");
        let body = format!(
            "--X\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n\
             openai/whisper-1\r\n\
             --X\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\n\
             use {secret} please\r\n\
             --X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.bin\"\r\n\r\n\
             \x00\x01rawfilebytes\r\n--X--\r\n"
        );
        let bytes = axum::body::Bytes::from(body.as_bytes().to_vec());
        let (masked, outcome) = mask_multipart_text_fields(
            &state,
            &axum::http::HeaderMap::new(),
            &bytes,
            Some("multipart/form-data; boundary=X"),
        )
        .unwrap();
        let text = String::from_utf8_lossy(&masked);
        assert!(!text.contains("multipartleakvalue"), "{text}");
        assert!(text.contains("openai/whisper-1"), "{text}");
        assert!(text.contains("rawfilebytes"), "{text}");
        assert!(outcome.is_some_and(|o| o.output_cfg.is_some()));
    }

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
    fn provider_access_hard_gates_bare_model_passthrough() {
        let dir = tempfile::tempdir().unwrap();
        let state = std::sync::Arc::new(crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let key = state.api_keys.try_create_scoped(
            "scoped", "user", Some("restricted"),
            vec!["gpt-x".into()], vec![], vec!["anthropic".into()],
            false, false, false, None, None, false, None,
        ).unwrap();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(axum::http::header::AUTHORIZATION, format!("Bearer {}", key.key).parse().unwrap());
        assert!(!super::scope_allows(&state, &headers, "openai", Some("gpt-x")));
        assert!(super::scope_allows(&state, &headers, "anthropic", Some("gpt-x")));
    }

    #[test]
    fn bare_search_entry_admits_no_search_sibling_route() {
        // Header-named, body-named and passthrough search all judge
        // `search_provider_scope_allows`: a bare `search` entry (or a
        // bare native-model entry) admits none of them; the
        // qualified grant admits exactly its provider, any spelling.
        let dir = tempfile::tempdir().unwrap();
        let state = std::sync::Arc::new(crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let headers_for = |models: Vec<&str>| {
            let key = state
                .api_keys
                .try_create_scoped(
                    "scoped",
                    "user",
                    Some("restricted"),
                    models.into_iter().map(str::to_string).collect(),
                    vec![],
                    vec![],
                    false,
                    false,
                    false,
                    None,
                    None,
                    false,
                    None,
                )
                .unwrap();
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {}", key.key).parse().unwrap(),
            );
            headers
        };
        for models in [vec!["search"], vec!["advanced"], vec!["auto"]] {
            let headers = headers_for(models);
            assert!(
                !super::search_provider_scope_allows(&state, &headers, "tavily"),
                "bare entry must not admit tavily search"
            );
        }
        let headers = headers_for(vec!["tavily/search"]);
        assert!(super::search_provider_scope_allows(&state, &headers, "tavily"));
        assert!(super::search_provider_scope_allows(&state, &headers, "TAVILY"));
        assert!(!super::search_provider_scope_allows(&state, &headers, "exa"));
        assert!(search_candidate_matches_provider(
            &search_candidate("tavily-search"),
            "Tavily"
        ));
    }

    #[test]
    fn rewrites_routing_id_to_native_model() {
        let out = rewrite_multipart_field(&form("openai/whisper-1"), None, "model", "whisper-1")
            .expect("field present");
        let s = String::from_utf8_lossy(&out);
        assert!(s.contains("name=\"model\"\r\n\r\nwhisper-1\r\n"), "{s}");
        assert!(!s.contains("openai/whisper-1"), "{s}");
    }

    #[test]
    fn leaves_file_part_byte_identical() {
        let original = form("openai/whisper-1");
        let out = rewrite_multipart_field(&original, None, "model", "whisper-1").unwrap();
        // The audio payload and its terminator must survive untouched.
        assert!(out.windows(12).any(|w| w == b"\x00\x01\x02\r\n--X--\r\n"));
        assert_eq!(
            original.len() - "openai/whisper-1".len() + "whisper-1".len(),
            out.len()
        );
    }

    #[test]
    fn absent_field_returns_none() {
        assert!(rewrite_multipart_field(b"--X\r\n\r\nhi\r\n--X--\r\n", None, "model", "x").is_none());
        assert!(rewrite_multipart_field(&form("whisper-1"), None, "prompt", "x").is_none());
    }

    #[test]
    fn malformed_framing_does_not_corrupt() {
        // A part header with no CRLF-CRLF separator: rewriting must bail out.
        let body = b"--X\r\nContent-Disposition: form-data; name=\"model\"";
        assert!(rewrite_multipart_field(body, None, "model", "whisper-1").is_none());
    }

    #[test]
    fn native_model_strips_only_this_providers_routing_prefix() {
        let parse = crate::model::parse_model;
        // Routing id addressed to the pinned provider: strip.
        assert_eq!(
            native_model_for(&parse("openai/whisper-1"), "openai").as_deref(),
            Some("whisper-1")
        );
        // Cross-provider prefix: a native slash id on this upstream
        // (OpenRouter-style `openai/gpt-4o`), forwarded verbatim.
        assert_eq!(native_model_for(&parse("openai/gpt-4o"), "openrouter"), None);
        // Unknown namespace slash id: never a routing prefix.
        assert_eq!(
            native_model_for(&parse("meta-llama/llama-3.1-405b"), "openrouter"),
            None
        );
        // Bare-model alias resolution is not a prefix to strip/expand.
        assert_eq!(native_model_for(&parse("sonnet"), "anthropic"), None);
    }

    #[test]
    fn search_combo_expansion_honors_step_restrictions() {
        use crate::server::combos_admin::{ComboTarget, ManagedCombo};
        let dir = tempfile::tempdir().unwrap();
        let state = crate::state::AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let conn = |id: &str, provider: &str| crate::server::providers_admin::ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: id.into(),
            provider: provider.into(),
            name: id.into(),
            api_key: Some(format!("key-{id}")),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: vec!["search".into()],
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        };
        for (id, provider) in [
            ("conn-t1", "tavily"),
            ("conn-t2", "tavily"),
            ("conn-e1", "exa"),
        ] {
            state.provider_connections.upsert(conn(id, provider)).unwrap();
        }
        let step = |target: &str| ComboTarget {
            target: target.into(),
            enabled: true,
            ..Default::default()
        };
        let combo = |name: &str, targets: Vec<ComboTarget>| {
            state.combos.upsert(ManagedCombo {
                id: format!("combo_{name}"),
                name: name.into(),
                targets,
                enabled: true,
                ..Default::default()
            });
        };
        let combo_unchecked = |name: &str, targets: Vec<ComboTarget>| {
            state.combos.seed_unchecked_for_tests(ManagedCombo {
                id: format!("combo_{name}"),
                name: name.into(),
                targets,
                enabled: true,
                ..Default::default()
            });
        };
        let ids = |name: &str| {
            search_combo_candidates(&state, name)
                .unwrap_or_else(|| panic!("{name} is a combo"))
                .iter()
                .map(|c| (c.connection_id.clone(), c.quota_only))
                .collect::<Vec<_>>()
        };

        combo("pinned", vec![ComboTarget {
            connection_id: Some("conn-t2".into()),
            ..step("tavily/search")
        }]);
        assert_eq!(ids("pinned"), vec![("conn-t2".to_string(), false)]);

        combo("subset", vec![ComboTarget {
            allowed_connection_ids: vec!["conn-t1".into()],
            ..step("tavily/search")
        }]);
        assert_eq!(ids("subset"), vec![("conn-t1".to_string(), false)]);

        // A pin on an account that does not exist fails closed, never
        // substitutes a sibling.
        combo("pin-missing", vec![ComboTarget {
            connection_id: Some("conn-gone".into()),
            ..step("tavily/search")
        }]);
        assert!(ids("pin-missing").is_empty());

        combo("inner", vec![step("exa/search")]);
        combo("outer", vec![ComboTarget {
            allowed_connection_ids: vec!["conn-e1".into()],
            ..step("inner")
        }]);
        assert_eq!(ids("outer"), vec![("conn-e1".to_string(), false)]);

        combo("reserve", vec![
            step("tavily/search"),
            ComboTarget {
                fallback_only_on_quota_exhaustion: true,
                ..step("exa/search")
            },
        ]);
        assert_eq!(
            ids("reserve"),
            vec![
                ("conn-t1".to_string(), false),
                ("conn-t2".to_string(), false),
                ("conn-e1".to_string(), true),
            ]
        );

        combo("hidden-step", vec![
            ComboTarget { hidden: true, ..step("tavily/search") },
            step("exa/search"),
        ]);
        assert_eq!(ids("hidden-step"), vec![("conn-e1".to_string(), false)]);

        // Empty-window schedule is a legacy stored shape write
        // validation now rejects; routing must still exclude it.
        combo_unchecked("scheduled", vec![
            ComboTarget {
                schedule: Some(crate::router::schedule::TargetSchedule {
                    timezone: "UTC".into(),
                    mode: None,
                    windows: Vec::new(),
                }),
                ..step("tavily/search")
            },
            step("exa/search"),
        ]);
        assert_eq!(ids("scheduled"), vec![("conn-e1".to_string(), false)]);

        // Cycles terminate and still field the reachable leaf.
        combo_unchecked("cycle-a", vec![step("cycle-b")]);
        combo_unchecked("cycle-b", vec![step("cycle-a"), step("exa/search")]);
        assert_eq!(ids("cycle-a"), vec![("conn-e1".to_string(), false)]);

        // Innermost wins, independently per kind, exactly as chat
        // dispatch: inner pin B under outer pin A serves B (not
        // nobody); inner subset [t2] under outer subset [t1]
        // serves t2 (not the empty intersection).
        combo("inner-pinned", vec![ComboTarget {
            connection_id: Some("conn-t2".into()),
            ..step("tavily/search")
        }]);
        combo_unchecked("outer-pinned", vec![ComboTarget {
            connection_id: Some("conn-t1".into()),
            ..step("inner-pinned")
        }]);
        assert_eq!(ids("outer-pinned"), vec![("conn-t2".to_string(), false)]);
        combo("inner-subset", vec![ComboTarget {
            allowed_connection_ids: vec!["conn-t2".into()],
            ..step("tavily/search")
        }]);
        combo_unchecked("outer-subset", vec![ComboTarget {
            allowed_connection_ids: vec!["conn-t1".into()],
            ..step("inner-subset")
        }]);
        assert_eq!(ids("outer-subset"), vec![("conn-t2".to_string(), false)]);
        // Pin and subset from different levels both apply.
        combo_unchecked("outer-pin-inner-subset", vec![ComboTarget {
            connection_id: Some("conn-t1".into()),
            ..step("inner-subset")
        }]);
        assert!(ids("outer-pin-inner-subset").is_empty());

        assert!(search_combo_candidates(&state, "not-a-combo").is_none());
    }

    #[test]
    fn detects_required_parts() {
        let body = form("openai/whisper-1");
        assert!(multipart_has_field(&body, None, "model"));
        assert!(multipart_has_field(&body, None, "file"));
        assert!(!multipart_has_field(&body, None, "language"));
        assert!(!multipart_has_field(b"--X--\r\n", None, "file"));
    }

    #[test]
    fn roxy1_aux_url_strips_chat_suffix() {
        assert_eq!(
            aux_url("https://api.example.com/v1/chat/completions", "rerank"),
            "https://api.example.com/v1/rerank"
        );
        assert_eq!(
            aux_url("https://api.example.com/v1/", "embeddings"),
            "https://api.example.com/v1/embeddings"
        );
        // Bare host gains /v1, matching chat + models derivations.
        assert_eq!(
            aux_url("https://api.dify.ai", "embeddings"),
            "https://api.dify.ai/v1/embeddings"
        );
        assert_eq!(
            aux_url("https://opengateway.gitlawb.com/v1/xiaomi-mimo", "embeddings"),
            "https://opengateway.gitlawb.com/v1/xiaomi-mimo/embeddings"
        );
    }

    #[test]
    fn roxy1_multipart_file_content_cannot_hijack_model() {
        let body = b"--BOUND\r\nContent-Disposition: form-data; name=\"file\"; filename=\"x.bin\"\r\n\r\nname=\"model\"\r\n\r\nevil\r\n--BOUND\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nopenai/whisper-1\r\n--BOUND--\r\n";
        assert_eq!(extract_multipart_model(body, None).as_deref(), Some("openai/whisper-1"));
        let rewritten = rewrite_multipart_field(body, None, "model", "whisper-1").unwrap();
        let text = String::from_utf8_lossy(&rewritten);
        assert!(text.contains("evil"), "file bytes preserved: {text}");
        assert!(text.contains("\r\nwhisper-1\r\n"));
        assert!(!text.contains("openai/whisper-1"));
    }

    #[test]
    fn roxy1_aux_validation_names_input() {
        let e = validate_aux_body("embeddings", &json!({"model": "m"})).unwrap_err();
        assert_eq!(e.param.as_deref(), Some("input"));
        let e = validate_aux_body("batches", &json!({})).unwrap_err();
        assert_eq!(e.param.as_deref(), Some("input_file_id"));
    }

    #[test]
    fn r27c_anthropic_batches_and_gemini_embeddings_shapes() {
        // Anthropic message-batch shape validates; malformed rows refuse.
        assert!(validate_aux_body(
            "batches",
            &json!({"requests": [{"custom_id": "a", "params": {"model": "claude-x", "messages": []}}]})
        )
        .is_ok());
        assert!(validate_aux_body(
            "batches",
            &json!({"requests": [{"params": {}}]})
        )
        .is_err());
        // Gemini embeddings mapping, single and batch.
        let (sub, body, model, batch) = gemini_embedding_transform(
            br#"{"model":"text-embedding-004","input":"hi","dimensions":256}"#,
        )
        .unwrap();
        assert_eq!(sub, "models/text-embedding-004:embedContent");
        assert_eq!(model, "text-embedding-004");
        assert!(!batch);
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["content"]["parts"][0]["text"], "hi");
        assert_eq!(body["outputDimensionality"], 256);
        let (sub, _, _, batch) = gemini_embedding_transform(
            br#"{"model":"m","input":["a","b"]}"#,
        )
        .unwrap();
        assert_eq!(sub, "models/m:batchEmbedContents");
        assert!(batch);
        let out = gemini_embedding_response(
            &json!({"embedding": {"values": [0.1, 0.2]}}),
            "m",
            false,
        )
        .unwrap();
        assert_eq!(out["data"][0]["embedding"][1], 0.2);
        assert!(out.get("usage").is_none(), "usage must not be invented");
    }

    #[test]
    fn roxy3_multipart_dialects() {
        // LF-only, unquoted name, preamble, filename before name.
        let lf = b"--X\nContent-Disposition: form-data; name=model\n\nopenai/whisper-1\n--X\nContent-Disposition: form-data; filename=\"a.mp3\"; name=\"file\"\n\nDATA\n--X--\n";
        assert_eq!(
            extract_multipart_model(lf, Some("multipart/form-data; boundary=X")).as_deref(),
            Some("openai/whisper-1")
        );
        assert!(multipart_has_field(lf, Some("multipart/form-data; boundary=X"), "file"));
        let preamble = b"preamble junk\r\n--X\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nopenai/whisper-1\r\n--X--\r\n";
        assert_eq!(
            extract_multipart_model(preamble, Some("multipart/form-data; boundary=X"))
                .as_deref(),
            Some("openai/whisper-1")
        );
        let dup = b"--X\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\na/b\r\n--X\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nc/d\r\n--X--\r\n";
        assert_eq!(multipart_field_count(dup, None, "model"), 2);
    }

    #[test]
    fn roxy3_aux_validation_types() {
        assert!(validate_aux_body("embeddings", &json!({"input": 123})).is_err());
        assert!(validate_aux_body("embeddings", &json!({"input": [123, null]})).is_err());
        assert!(validate_aux_body("embeddings", &json!({"input": ["a"]})).is_ok());
        assert!(validate_aux_body("rerank", &json!({"query": "q", "documents": "s"})).is_err());
        assert!(validate_aux_body(
            "rerank",
            &json!({"query": "q", "documents": ["d"], "top_n": -5})
        )
        .is_err());
        assert!(validate_aux_body("images/generations", &json!({"prompt": 123})).is_err());
        assert!(validate_aux_body("audio/speech", &json!({"input": "hi"})).is_err());
        assert!(validate_aux_body(
            "batches",
            &json!({"input_file_id": "f", "endpoint": "banana", "completion_window": "24h"})
        )
        .is_err());
        assert!(validate_aux_body(
            "batches",
            &json!({"input_file_id": "f", "endpoint": "/v1/chat/completions"})
        )
        .is_err());
    }

    #[test]
    fn roxy3_aux_url_query_base() {
        assert_eq!(
            aux_url("https://example.com/v1?api-version=x", "embeddings"),
            "https://example.com/v1/embeddings?api-version=x"
        );
        assert_eq!(
            aux_url("https://example.com/v1?api-version=x", "files?limit=3"),
            "https://example.com/v1/files?api-version=x&limit=3"
        );
    }

    #[test]
    fn roxy3_tail_usage_extraction() {
        let tail = br#"...{"data":[1,2],"usage":{"prompt_tokens":999,"completion_tokens":3}}"#;
        let usage = extract_json_object_after(tail, "\"usage\"").unwrap();
        assert_eq!(usage["prompt_tokens"], 999);
    }
}
