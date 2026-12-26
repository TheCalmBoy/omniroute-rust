//! Unified error type + OpenAI error shape mapping (parity with
//! `open-sse/config/errorConfig.ts#ERROR_TYPES`).

use crate::format::Format;
use serde_json::{Value, json};
use std::fmt;

/// Error taxonomy per HTTP status, mirroring ERROR_TYPES.
pub fn error_type_for(status: u16) -> (&'static str, &'static str) {
    match status {
        400 => ("invalid_request_error", "bad_request"),
        401 => ("authentication_error", "invalid_api_key"),
        402 => ("payment_required", "payment_required"),
        403 => ("permission_error", "permission_denied"),
        404 => ("invalid_request_error", "model_not_found"),
        405 => ("invalid_request_error", "method_not_allowed"),
        408 => ("invalid_request_error", "request_timeout"),
        409 => ("invalid_request_error", "conflict"),
        415 => ("invalid_request_error", "unsupported_media_type"),
        413 => ("invalid_request_error", "context_length_exceeded"),
        422 => ("invalid_request_error", "unprocessable_entity"),
        429 => ("rate_limit_error", "rate_limit_exceeded"),
        529 => ("overloaded_error", "overloaded_error"),
        499 => ("invalid_request_error", "client_disconnected"),
        501 => ("server_error", "not_implemented"),
        500 => ("server_error", "internal_error"),
        502 => ("server_error", "bad_gateway"),
        503 => ("server_error", "service_unavailable"),
        504 => ("server_error", "gateway_timeout"),
        // Unknown 4xx is the caller's fault, not an internal error:
        // clients retry internal errors, and a 409/415 is not retryable.
        400..=499 => ("invalid_request_error", "bad_request"),
        _ => ("server_error", "internal_error"),
    }
}

pub fn default_error_message(status: u16) -> &'static str {
    match status {
        400 => "The request was malformed or missing required parameters.",
        401 => "Authentication failed: invalid or missing credentials.",
        402 => "Payment required: the provider account has no active billing.",
        403 => "Permission denied for this request.",
        404 => "The requested resource or model was not found.",
        405 => "The method is not allowed for this route.",
        408 => "The request timed out.",
        409 => "The request conflicts with the current state.",
        415 => "The request media type is not supported.",
        413 => "Request body exceeds the maximum context length accepted by this endpoint.",
        429 => "Rate limit exceeded, please retry later.",
        499 => "Client disconnected before the response completed.",
        501 => "This feature is not implemented.",
        500 => "Internal server error.",
        502 => "Bad gateway: upstream returned an invalid response.",
        503 => "Service unavailable: upstream is temporarily down.",
        504 => "Gateway timeout: upstream did not respond in time.",
        400..=499 => "The request was malformed or missing required parameters.",
        _ => "Internal server error.",
    }
}

/// Gateway-level API error rendered in OpenAI shape.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
    pub etype: String,
    pub code: String,
    /// Authoritative rate-limit signal parsed from the upstream response
    /// (Retry-After / x-ratelimit-* / Gemini body), when present. Carried
    /// for cooldown/estimation; rendered to clients only as the
    /// dimension-capped Retry-After in `into_response_for`, never raw.
    pub rate_limit: Option<crate::router::ratelimit::RateLimitSignal>,
    /// Request parameter this error blames (`n`, `temperature`, ...),
    /// rendered as the OpenAI error `param` field. Unsupported-parameter
    /// refusals must name the parameter, never drop it silently.
    pub param: Option<String>,
    /// Gateway-generated correlation id, rendered in the body and as
    /// `x-request-id` so a client report can be matched to gateway logs.
    pub request_id: String,
    /// Upstream's own request id when it supplied one (never a credential).
    pub upstream_request_id: Option<String>,
    /// Bounded, secret-scrubbed structured detail from the upstream.
    pub details: Option<Value>,
}

tokio::task_local! {
    /// Correlation id of the inbound request being served, set by the
    /// request-id middleware. `ApiError` adopts it instead of minting
    /// an unrelated id, so the error body, the `x-request-id` header
    /// and the access log line all carry the same value.
    pub static CURRENT_REQUEST_ID: String;
}

/// The current request's correlation id, or a fresh one outside a
/// request scope (background tasks, tests, CLI).
pub fn current_request_id() -> String {
    CURRENT_REQUEST_ID
        .try_with(|id| id.clone())
        .unwrap_or_else(|_| new_request_id())
}

impl ApiError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        let (etype, code) = error_type_for(status);
        Self {
            status,
            // Bounded, control-free echo: a 100k model name or upstream
            // body must not reflect unbounded into responses/logs.
            message: crate::sanitize_log_field(&message.into())
                .chars()
                .take(500)
                .collect(),
            etype: etype.to_string(),
            code: code.to_string(),
            rate_limit: None,
            param: None,
            request_id: current_request_id(),
            upstream_request_id: None,
            details: None,
        }
    }


    /// Named constructors for the common statuses. Prefer these over
    /// `ApiError::new(<magic number>, …)` at call sites: the status
    /// cannot drift from the intent the name states, and a typo'd
    /// number no longer compiles into a wrong-but-plausible error.
    /// Each is exactly `Self::new(status, message)` — same type/code
    /// mapping, same bounding — so migrating a call site is a pure
    /// rename. Migrate fix-when-touching; do not sweep the tree.
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(401, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(403, message)
    }

    /// A real quota/spend exhaustion (429): the only gateway-minted
    /// `insufficient_quota`, so clients branching on it never see it
    /// for a mere permission refusal.
    pub fn insufficient_quota(message: impl Into<String>) -> Self {
        let mut e = Self::new(429, message);
        e.etype = "insufficient_quota".into();
        e.code = "insufficient_quota".into();
        e
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(404, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(409, message)
    }

    pub fn unprocessable_entity(message: impl Into<String>) -> Self {
        Self::new(422, message)
    }

    pub fn too_many_requests(message: impl Into<String>) -> Self {
        Self::new(429, message)
    }

    pub fn internal_error(message: impl Into<String>) -> Self {
        Self::new(500, message)
    }

    pub fn bad_gateway(message: impl Into<String>) -> Self {
        Self::new(502, message)
    }

    pub fn service_unavailable(message: impl Into<String>) -> Self {
        Self::new(503, message)
    }

    /// 400 naming the offending/unsupported request parameter.
    pub fn invalid_param(param: &str, message: impl Into<String>) -> Self {
        let mut e = Self::new(400, message);
        e.code = "invalid_parameter".into();
        e.param = Some(crate::sanitize_log_field(param));
        e
    }

    pub fn unsupported_param(param: &str, lane: &str) -> Self {
        let mut e = Self::new(
            400,
            format!("parameter '{param}' is not supported on the {lane} lane; remove it or choose a model that supports it"),
        );
        e.code = "unsupported_parameter".into();
        e.param = Some(crate::sanitize_log_field(param));
        e
    }

    /// A restricted API key asked for a model/combm outside its allow list.
    ///
    /// Its own type so clients can distinguish "your key may not call this"
    /// from a quota/plan error (a bare 403 is `permission_denied`;
    /// `insufficient_quota` is reserved for actual quota verdicts, or
    /// clients read a permission refusal as a billing problem).
    pub fn model_not_allowed(key_name: &str, model: &str) -> Self {
        let mut e = Self::new(
            403,
            format!(
                "API key '{key_name}' is restricted to a model allow list; '{model}' is not on it. \
                 Ask an administrator to add it on the API keys page."
            ),
        );
        e.etype = "permission_error".into();
        e.code = "model_not_allowed".into();
        e
    }

    /// A key with a provider allow list asked for a model/combo that
    /// only routes to providers outside that list. Distinct code from
    /// `model_not_allowed` so the operator fixes the provider list,
    /// not the model list.
    pub fn provider_not_allowed(key_name: &str, model: &str, allowed: &[String]) -> Self {
        let mut e = Self::new(
            403,
            format!(
                "API key '{key_name}' is restricted to provider(s) [{}]; '{model}' is not served by any of them. \
                 Ask an administrator to widen the key's allowed providers on the API keys page.",
                allowed.join(", ")
            ),
        );
        e.etype = "permission_error".into();
        e.code = "provider_not_allowed".into();
        e
    }

    /// Over-limit request body, rendered as a context-size error.
    ///
    /// A bare 413 reads as an unretryable bad request to agent clients, which
    /// then fail the turn; wording and code here name a context bound, so a
    /// client with context compaction (the DSH harness, Claude Code, ...)
    /// compacts the conversation and retries instead of giving up.
    pub fn request_too_large(limit_bytes: usize, declared_bytes: Option<usize>) -> Self {
        Self::request_too_large_for(limit_bytes, declared_bytes, true)
    }

    /// `context_bound` is true only on chat-family routes, where naming a
    /// context bound lets compaction-owning clients shrink and retry. On
    /// aux routes (embeddings, files, ...) the same code was a lie.
    pub fn request_too_large_for(
        limit_bytes: usize,
        declared_bytes: Option<usize>,
        context_bound: bool,
    ) -> Self {
        let got = declared_bytes
            .map(|n| format!("{n} bytes"))
            .unwrap_or_else(|| "unknown size".to_string());
        let mut e = Self::new(
            413,
            if context_bound {
                format!(
                    "Request body exceeds the maximum context length accepted by this gateway \
                     (limit {limit_bytes} bytes, request {got}). Compact the conversation context \
                     and retry, or raise OMNIROUTE_MAX_BODY_BYTES."
                )
            } else {
                format!(
                    "Request body exceeds the maximum size accepted by this gateway \
                     (limit {limit_bytes} bytes, request {got})."
                )
            },
        );
        e.code = if context_bound {
            "context_length_exceeded".into()
        } else {
            "payload_too_large".into()
        };
        e
    }

    /// Request larger than every candidate model's context window.
    ///
    /// Distinct from `404 model_not_found`: the model exists, the conversation
    /// does not fit. Clients that own context compaction (the DSH harness,
    /// Claude Code, ...) route on this and retry after shrinking the context.
    pub fn context_window_exceeded(required_tokens: i64, window_tokens: i64, model: &str) -> Self {
        let mut e = Self::new(
            400,
            format!(
                "Request exceeds the model context window: estimated {required_tokens} tokens \
                 is larger than the {window_tokens} token context window of '{model}'. \
                 Reduce the conversation context and retry."
            ),
        );
        e.code = "context_length_exceeded".into();
        e
    }

    /// The upstream zero-cost lane's own gate refused this gateway.
    ///
    /// OpenCode's free tier answers `403 FreeTierError` to request shapes it
    /// does not accept. Forwarding that status is misleading: clients
    /// classify a bare 401/403 as an authentication failure while the truth
    /// is an upstream policy on a free lane, with the caller's key and this
    /// gateway's quota both untouched. Report a retryable
    /// `503 service_unavailable` instead, keeping the wording free of the
    /// tokens `401`/`403` because clients match those substrings too.
    pub fn free_lane_unavailable(detail: &str) -> Self {
        let detail = redact_auth_status_tokens(detail.trim());
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!(" Upstream said: {detail}")
        };
        let mut e = Self::new(
            503,
            format!(
                "The zero-cost OpenCode lane is unavailable: its upstream gate refused this \
                 request (that tier may only be driven from inside the OpenCode client, or the \
                 upstream is restricting this network/region). No API key or gateway quota is at \
                 fault — retry later, or select a keyed model.{suffix}"
            ),
        );
        e.etype = "service_unavailable".into();
        e.code = "free_lane_unavailable".into();
        e
    }

    /// The built-in OpenCode free lane is off until the operator opts in.
    /// Distinct from `model_not_found`: the model exists, but this gateway
    /// must not egress to a provider the operator never added (or enabled)
    /// until they say so. The message names the exact setting to flip.
    pub fn free_lane_opt_in_required() -> Self {
        let mut e = Self::new(
            403,
            "The built-in OpenCode Zen free lane is disabled: this gateway does not contact              opencode.ai until you opt in. Enable it in the dashboard settings              (free_lane.enabled) or set OMNIROUTE_OPENCODE_FREE_ENABLED=true, then retry;              or select a provider you added yourself.",
        );
        e.etype = "invalid_request_error".into();
        e.code = "free_lane_opt_in_required".into();
        e
    }

    pub fn not_found_unknown_route(path: &str) -> Self {
        let mut e = Self::new(404, format!("Unknown route: {path}"));
        e.etype = "not_found".into();
        e.code = "unknown_route".into();
        e
    }

    /// The resolved model exists but cannot take this request's attachment
    /// kind. Its own code (not a bare `bad_request`) so clients can tell a
    /// fixable input apart from a malformed request; the code used to ride
    /// only inside the message text, where no client branches on it.
    pub fn unsupported_modality(model: &str, modality: &str) -> Self {
        let mut e = Self::new(400, format!("model '{model}' does not accept {modality}"));
        e.etype = "invalid_request_error".into();
        e.code = "unsupported_modality".into();
        e
    }

    /// A combo whose steps are all outside their active hours: it will serve
    /// again later, so this is a retryable 503 with its own code, not a
    /// generic `service_unavailable` (and not a missing model).
    pub fn combo_schedule_inactive(combo: &str) -> Self {
        let mut e = Self::new(503, format!("combo '{combo}' has no active targets at this time"));
        e.etype = "server_error".into();
        e.code = "combo_schedule_inactive".into();
        e
    }

    /// A provider id the gateway cannot resolve. The status depends on who
    /// named it (a client naming one on a passthrough route gets 404; a
    /// combo step pointing at a deleted provider is a server-side 500), but
    /// the code is the same either way — never `model_not_found`, which
    /// blames the model id.
    pub fn unknown_provider(status: u16, provider: &str) -> Self {
        let mut e = Self::new(status, format!("unknown provider '{provider}'"));
        e.code = "provider_not_found".into();
        e
    }

    /// Transport failure talking to an upstream. The raw transport error
    /// embeds the full request URL (`error sending request for url (...)`),
    /// and a configured base URL can carry credentials in its userinfo or
    /// query — that must never reach an inference client, so the URL (and
    /// anything past a bounded length) is stripped here, once, for every
    /// network/read error site.
    pub fn network_error(detail: impl fmt::Display) -> Self {
        let detail = detail.to_string();
        if is_timeout_detail(&detail) {
            return Self::new(504, "gateway timeout: upstream did not respond in time");
        }
        Self::new(502, format!("network error: {}", sanitize_transport_detail(&detail)))
    }

    /// Upstream body read failure; same URL-stripping as `network_error`.
    pub fn upstream_read_error(detail: impl fmt::Display) -> Self {
        let detail = detail.to_string();
        if is_timeout_detail(&detail) {
            return Self::new(504, "gateway timeout: upstream did not respond in time");
        }
        Self::new(
            502,
            format!("upstream read error: {}", sanitize_transport_detail(&detail)),
        )
    }

    pub fn to_json(&self) -> Value {
        json!({
            "error": {
                "message": self.message,
                "type": self.etype,
                "param": self.param.clone().map(Value::String).unwrap_or(Value::Null),
                "code": self.code,
                "request_id": self.request_id,
                "upstream_request_id": self.upstream_request_id,
                "details": self.details,
            }
        })
    }

    /// Render in the inbound API's own error shape. An Anthropic client
    /// (`/v1/messages`) parses `{"type":"error","error":{"type","message"}}`
    /// with Anthropic's type vocabulary; handing it the OpenAI envelope
    /// (and types like `insufficient_quota` / `server_error`) makes SDKs and
    /// agent harnesses misclassify the failure. The gateway `code` rides
    /// along as an extra field so code-branching clients (context
    /// compaction on `context_length_exceeded`, quota waits) keep working.
    /// Gemini has no inbound route today; its shape is rendered anyway so a
    /// future Gemini funnel cannot silently inherit the OpenAI envelope.
    pub fn to_json_for(&self, format: Format) -> Value {
        match format {
            Format::Claude => json!({
                "type": "error",
                // Anthropic puts request_id at the top level.
                "request_id": self.request_id,
                "error": {
                    "type": anthropic_error_type(self.status, &self.etype),
                    "message": self.message,
                    "code": self.code,
                    "param": self.param.clone().map(Value::String).unwrap_or(Value::Null),
                }
            }),
            Format::Gemini => json!({
                "error": {
                    "code": self.status,
                    "message": self.message,
                    "status": google_error_status(self.status),
                    "param": self.param.clone().map(Value::String).unwrap_or(Value::Null),
                    "request_id": self.request_id,
                }
            }),
            _ => self.to_json(),
        }
    }

    /// `IntoResponse` in the inbound format's error shape (see `to_json_for`).
    pub fn into_response_for(self, format: Format) -> axum::response::Response {
        use axum::http::StatusCode;
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut resp = axum::response::Response::builder()
            .status(status)
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(self.to_json_for(format).to_string()))
            .unwrap();
        resp.headers_mut().insert("x-accel-buffering", "no".parse().unwrap());
        if let Ok(v) = axum::http::HeaderValue::from_str(&self.request_id) {
            resp.headers_mut().insert("x-request-id", v);
        }
        // Dimension-capped cooldown, never the raw signal (up to 31d
        // from a minute bucket / dimension-less retryDelay, while the
        // gateway only cools for the bucket window or 900s). Callers
        // that compute their own value overwrite this header.
        if let Some(ms) = self.rate_limit.as_ref().and_then(|signal| {
            let raw_ms = signal.retry_after_ms?;
            let now_ms = crate::router::quota::now_ms();
            let capped_ms = signal
                .capped_cooldown_until_ms(now_ms)
                .map(|until_ms| until_ms.saturating_sub(now_ms))
                .unwrap_or(raw_ms);
            Some(capped_ms.max(1_000))
        }) {
            let secs = ms.div_ceil(1000).max(1);
            if let Ok(v) = axum::http::HeaderValue::from_str(&secs.to_string()) {
                resp.headers_mut()
                    .insert(axum::http::header::RETRY_AFTER, v);
            }
        }
        resp
    }
}

pub fn new_request_id() -> String {
    format!("req_{}", uuid::Uuid::new_v4().simple())
}

fn is_timeout_detail(detail: &str) -> bool {
    let d = detail.to_ascii_lowercase();
    d.contains("timed out") || d.contains("timeout") || d.contains("deadline exceeded")
}

/// Anthropic's error-type vocabulary, by status. An upstream/gateway type
/// that is already Anthropic vocabulary (`overloaded_error`,
/// `permission_error`, `rate_limit_error`, ...) stands; OpenAI-only types
/// (`insufficient_quota`, `server_error`, `not_found`) are translated.
fn anthropic_error_type(status: u16, etype: &str) -> &str {
    // Status wins: the gateway taxonomy reuses `invalid_request_error` for
    // a 404 model_not_found, but Anthropic clients expect `not_found_error`
    // there. Only statuses without an Anthropic mapping fall back to an
    // already-Anthropic upstream type (e.g. `overloaded_error` on a 503).
    match status {
        400 | 405 | 422 => "invalid_request_error",
        401 => "authentication_error",
        402 => "billing_error",
        403 => "permission_error",
        404 => "not_found_error",
        413 => "request_too_large",
        429 => "rate_limit_error",
        529 => "overloaded_error",
        _ => {
            const ANTHROPIC_TYPES: [&str; 9] = [
                "invalid_request_error",
                "authentication_error",
                "billing_error",
                "permission_error",
                "not_found_error",
                "request_too_large",
                "rate_limit_error",
                "api_error",
                "overloaded_error",
            ];
            if ANTHROPIC_TYPES.contains(&etype) {
                etype
            } else {
                "api_error"
            }
        }
    }
}

/// Google's canonical error status string for an HTTP status (Gemini shape).
fn google_error_status(status: u16) -> &'static str {
    match status {
        400 => "INVALID_ARGUMENT",
        401 => "UNAUTHENTICATED",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        409 => "ABORTED",
        429 => "RESOURCE_EXHAUSTED",
        499 => "CANCELLED",
        501 => "UNIMPLEMENTED",
        503 => "UNAVAILABLE",
        504 => "DEADLINE_EXCEEDED",
        _ => "INTERNAL",
    }
}

/// Strip URLs (which may embed credentials) and bound the length of a
/// transport-error detail before it is shown to a client. The operator
/// still gets the full error in the gateway log at the call site.
fn sanitize_transport_detail(detail: &str) -> String {
    let mut out = String::with_capacity(detail.len());
    let mut rest = detail;
    loop {
        let Some(start) = rest.find("http://").or_else(|| rest.find("https://")) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let url = &rest[start..];
        let end = url
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '"' | '\''))
            .unwrap_or(url.len());
        out.push_str("<upstream>");
        rest = &url[end..];
    }
    // reqwest appends ` for url (<upstream>)`; drop the now-empty husk.
    let out = out.replace(" for url (<upstream>)", "").replace(" (<upstream>)", "");
    let out = out.trim();
    if out.chars().count() > 300 {
        let mut capped: String = out.chars().take(300).collect();
        capped.push('…');
        capped
    } else {
        out.to_string()
    }
}

/// Replace authentication-looking status tokens inside free text.
fn redact_auth_status_tokens(text: &str) -> String {
    let mut out: String = text.replace("403", "4xx").replace("401", "4xx");
    if out.chars().count() > 300 {
        out = out.chars().take(300).collect();
        out.push('…');
    }
    out
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{} {} {}] {}", self.status, self.etype, self.code, self.message)
    }
}

impl std::error::Error for ApiError {}

impl axum::response::IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        Into::<axum::response::Response>::into(self)
    }
}

impl From<ApiError> for axum::response::Response {
    fn from(e: ApiError) -> Self {
        // Default envelope is OpenAI's; inbound-format-aware callers use
        // `into_response_for` so Anthropic clients get Anthropic's shape.
        e.into_response_for(Format::OpenAI)
    }
}

/// Classification of an upstream failure, driving fallback/cooldown policy
/// (parity with `open-sse/services/accountFallback.ts#checkFallbackError` and
/// `RateLimitReason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// 401/403 auth error
    Auth,
    /// 402 payment required
    Payment,
    /// 404 model not found
    NotFound,
    /// 429 rate limit / quota
    RateLimit,
    /// 5xx transient server error
    Server,
    /// 400 bad request (usually client-fixable)
    Client,
    /// network/timeout, no status
    Network,
}

impl FailureKind {
    pub fn from_status(status: u16) -> Self {
        match status {
            400 | 409 | 422 => FailureKind::Client,
            401 | 403 => FailureKind::Auth,
            402 => FailureKind::Payment,
            404 => FailureKind::NotFound,
            408 => FailureKind::Server,
            429 => FailureKind::RateLimit,
            499 => FailureKind::Network,
            s if s >= 500 => FailureKind::Server,
            _ => FailureKind::Server,
        }
    }

    /// Classify an upstream status using its error text for nonstandard 400 rate limits.
    pub(crate) fn from_status_and_message(status: u16, message: &str) -> Self {
        if status == 400 && is_nonstandard_400_rate_limit_text(message) {
            FailureKind::RateLimit
        } else {
            Self::from_status(status)
        }
    }

    pub fn is_fallback_trigger(&self) -> bool {
        matches!(
            self,
            FailureKind::Auth
                | FailureKind::Payment
                | FailureKind::NotFound
                | FailureKind::RateLimit
                | FailureKind::Server
                | FailureKind::Network
        )
    }
}

/// Recognize rate-limit wording used by providers that return HTTP 400 instead of 429.
fn is_nonstandard_400_rate_limit_text(message: &str) -> bool {
    let text = message.to_lowercase();
    let malformed = [
        "improperly formed request",
        "messages must alternate",
        "empty message",
        "empty content",
        "does not support assistant message prefill",
        "conversation must end with a user message",
    ];
    let overflow = [
        "input is too long",
        "input too long",
        "too many tokens",
        "prompt is too long",
        "context window",
        "maximum context",
        "context_length_exceeded",
        "context limit",
        "context exceeded",
        "context overflow",
        "token limit",
        "request too large",
    ];
    let has_bad_function_name = (text.contains("function") || text.contains("tool_call"))
        && text.contains("name")
        && ["blank", "empty", "missing"].iter().any(|pattern| text.contains(pattern));
    let has_invalid_parameter = has_parameter_validation_text(&text);
    let has_bad_credential = ["invalid api key", "expired api key", "authentication failed"]
        .iter()
        .any(|pattern| text.contains(pattern));
    let model_access = [
        "model_not_found",
        "model not found",
        "model does not exist",
        "model is not available",
        "unsupported model",
        "model access denied",
        "does not have permission to access this model",
    ];
    if malformed.iter().any(|pattern| text.contains(pattern))
        || has_bad_function_name
        || overflow.iter().any(|pattern| text.contains(pattern))
        || has_invalid_parameter
        || !has_bad_credential && model_access.iter().any(|pattern| text.contains(pattern))
        || text.contains("function is temporarily degraded")
        || text.contains("function_degraded")
    {
        return false;
    }

    contains_optional_separator(&text, "high", "frequency")
        || (text.contains("non-compliant") && text.contains("frequen"))
        || text.contains("too many requests")
        || contains_optional_separator(&text, "rate", "limit")
        || text.contains("频繁")
        || text.contains("频率")
}

/// Match the source pattern `left.*right` on one line: JavaScript's `.` does
/// not cross a line break, so `right` must occur before the next newline.
fn contains_ordered_on_line(text: &str, left: &str, right: &str) -> bool {
    text.match_indices(left).any(|(index, matched)| {
        let suffix = &text[index + matched.len()..];
        let line_end = suffix.find(|c| c == '\n' || c == '\r').unwrap_or(suffix.len());
        suffix[..line_end].contains(right)
    })
}

/// Match the source pattern `\b<qualifier>\s+<noun>\b` for one qualifier.
fn contains_qualifier_noun(text: &str, qualifier: &str, nouns: &[&str]) -> bool {
    text.match_indices(qualifier).any(|(index, matched)| {
        if index > 0 && is_javascript_word_byte(text.as_bytes().get(index - 1).copied()) {
            return false;
        }
        let rest = &text[index + matched.len()..];
        let trimmed = rest.trim_start_matches(char::is_whitespace);
        if trimmed.len() == rest.len() {
            return false;
        }
        nouns.iter().any(|noun| {
            trimmed
                .strip_prefix(noun)
                .is_some_and(|after| !is_javascript_word_byte(after.as_bytes().first().copied()))
        })
    })
}

/// Match the source pattern for `extra`/`additional` inputs, properties, or
/// fields followed by `not permitted`/`not allowed`.
fn contains_extra_rejection(text: &str) -> bool {
    const NOUNS: [&str; 6] = ["input", "inputs", "property", "properties", "field", "fields"];
    ["extra", "additional"].iter().any(|qualifier| {
        text.match_indices(qualifier).any(|(index, matched)| {
            if index > 0 && is_javascript_word_byte(text.as_bytes().get(index - 1).copied()) {
                return false;
            }
            let rest = &text[index + matched.len()..];
            let trimmed = rest.trim_start_matches(char::is_whitespace);
            if trimmed.len() == rest.len() {
                return false;
            }
            NOUNS.iter().any(|noun| {
                let Some(after) = trimmed.strip_prefix(noun) else { return false };
                if is_javascript_word_byte(after.as_bytes().first().copied()) {
                    return false;
                }
                let line_end = after.find(|c| c == '\n' || c == '\r').unwrap_or(after.len());
                let tail = &after[..line_end];
                tail.contains("not permitted") || tail.contains("not allowed")
            })
        })
    })
}

/// Parameter-validation wording that must keep a 400 out of the rate-limit
/// class (parity with `PARAM_VALIDATION_PATTERNS` in `accountFallback.ts`).
fn has_parameter_validation_text(text: &str) -> bool {
    const FIELD_NOUNS: [&str; 8] = [
        "field", "fields", "property", "properties", "parameter", "parameters", "input", "inputs",
    ];
    contains_ordered_on_line(text, "max_tokens", "illegal")
        || contains_ordered_on_line(text, "max_tokens", "must be")
        || contains_ordered_on_line(text, "max_tokens", "range")
        || text.contains("parameter is illegal")
        || contains_ordered_on_line(text, "is illegal", "range")
        || contains_extra_rejection(text)
        || ["unknown", "unrecognized", "unexpected", "invalid"]
            .iter()
            .any(|qualifier| contains_qualifier_noun(text, qualifier, &FIELD_NOUNS))
}

/// Match the source pattern `left.?right` without bringing a regex dependency into routing.
fn contains_optional_separator(text: &str, left: &str, right: &str) -> bool {
    text.match_indices(left).any(|(index, matched)| {
        let suffix = &text[index + matched.len()..];
        if suffix.starts_with(right) {
            return true;
        }
        let Some(separator) = suffix.chars().next() else { return false };
        !matches!(separator, '\n' | '\r') && suffix[separator.len_utf8()..].starts_with(right)
    })
}

/// Word-bounded phrases that mean the account's quota is *durably* spent rather
/// than a transient per-minute window (parity with `hasTerminalQuotaText` in
/// `open-sse/services/combo/quotaExhaustion.ts`).
///
/// This is a phrase list, not a keyword denylist: a value such as
/// "quota exhausted" (as in `your token-plan quota has been exhausted`) is a
/// rate-limit verdict, because only these three phrasings - and the case
/// variants of them - prove the account cannot recover on the same window.
const TERMINAL_QUOTA_PHRASES: [&str; 4] = [
    "billing hard limit reached",
    "credit exhausted",
    "credits exhausted",
    "subscription quota exhausted",
];

/// JavaScript `\b` word boundaries, which use `[A-Za-z0-9_]` and treat every
/// non-ASCII byte as non-word. Accepting punctuation - parentheses, quotes,
/// hyphens - as a boundary is part of that contract and intentional.
fn is_javascript_word_byte(byte: Option<u8>) -> bool {
    byte.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn contains_word_bounded(haystack: &str, phrase: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut search_from = 0;
    while let Some(offset) = haystack[search_from..].find(phrase) {
        let begin = search_from + offset;
        let end = begin + phrase.len();
        let preceded_by_boundary =
            begin == 0 || !is_javascript_word_byte(Some(bytes[begin - 1]));
        let followed_by_boundary =
            end == haystack.len() || !is_javascript_word_byte(bytes.get(end).copied());
        if preceded_by_boundary && followed_by_boundary {
            return true;
        }
        // Advance one byte, not the whole phrase: the boundary check rejected
        // only this occurrence, and a later occurrence of the same letters
        // must still be found.
        search_from = begin + 1;
    }
    false
}

/// Structured error codes/types that prove an account's quota is *durably*
/// spent (parity with `TERMINAL_QUOTA_CODES` in
/// `open-sse/services/combo/quotaExhaustion.ts`).
///
/// Matched case-insensitively against either the upstream
/// `structuredError.code` (our `ApiError.code`) or `structuredError.type` (our
/// `ApiError.etype`), and only after the 402/429/403 status gate. Note that
/// `insufficient_quota`/`quota_exhausted` only ever arrive as an
/// upstream's own structured verdict (a bare gateway 403 is
/// `permission_denied`), so matching them cannot turn a permission
/// refusal into a terminal quota park.
const TERMINAL_QUOTA_CODES: [&str; 5] = [
    "billing_hard_limit_reached",
    "credits_exhausted",
    "insufficient_quota",
    "quota_exhausted",
    "authz_insufficient_balance",
];

/// Whether the structured error code or type names a terminal, account-level
/// quota exhaustion. Case-insensitive, and either field qualifies - the
/// upstream may put the verdict in `code` or in `type`.
///
/// Structured codes are classified separately from the rendered *text* (see
/// `has_terminal_quota_text`); the combo lane verdict consults both.
pub fn has_terminal_quota_code(code: &str, etype: &str) -> bool {
    let (code, etype) = (code.to_lowercase(), etype.to_lowercase());
    TERMINAL_QUOTA_CODES
        .iter()
        .any(|candidate| *candidate == code.as_str() || *candidate == etype.as_str())
}

/// Whether the rendered error text names a terminal, account-level quota
/// exhaustion. Only the text form is considered; structured error codes are
/// classified separately by `has_terminal_quota_code`.
pub fn has_terminal_quota_text(message: &str) -> bool {
    let lower = message.to_lowercase();
    TERMINAL_QUOTA_PHRASES
        .iter()
        .any(|phrase| contains_word_bounded(&lower, phrase))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_status_to_openai_error_type() {
        assert_eq!(error_type_for(401).0, "authentication_error");
        assert_eq!(error_type_for(401).1, "invalid_api_key");
        assert_eq!(error_type_for(429).0, "rate_limit_error");
        assert_eq!(error_type_for(403), ("permission_error", "permission_denied"));
        assert_eq!(error_type_for(503).1, "service_unavailable");
        assert_eq!(error_type_for(404).1, "model_not_found");
    }

    #[test]
    fn nonstandard_400_rate_limit_text_keeps_its_client_error_exclusions() {
        for message in [
            "Detected high-frequency requests",
            "Detected high frequency requests",
            "non-compliant frequency of requests",
            "too many requests",
            "rate limit exceeded",
            "频繁请求",
            "请求频率过高",
        ] {
            assert_eq!(
                FailureKind::from_status_and_message(400, message),
                FailureKind::RateLimit,
                "expected rate-limit classification for {message:?}"
            );
        }

        for message in [
            "improperly formed request: high frequency",
            "maximum context length exceeded: rate limit",
            "max_tokens range is invalid: rate limit",
            "model not found: rate limit",
            "ordinary bad request",
            "non-compliant content policy violation",
            "invalid parameter: frequency_penalty out of range",
        ] {
            assert_eq!(
                FailureKind::from_status_and_message(400, message),
                FailureKind::Client,
                "expected client classification for {message:?}"
            );
        }

        assert_eq!(
            FailureKind::from_status_and_message(503, "rate limit"),
            FailureKind::Server
        );
    }

    #[test]
    fn parameter_validation_exclusions_require_a_field_noun() {
        assert_eq!(
            FailureKind::from_status_and_message(400, "unknown rate-limit header field"),
            FailureKind::RateLimit
        );
        assert_eq!(
            FailureKind::from_status_and_message(400, "unknown field: too many requests"),
            FailureKind::Client
        );
    }

    #[test]
    fn terminal_quota_text_matches_every_phrase_and_case() {
        let cases = [
            ("billing hard limit reached", "billing hard limit reached"),
            ("Billing Hard Limit Reached", "billing hard limit reached"),
            ("BILLING HARD LIMIT REACHED", "billing hard limit reached"),
            ("Credit exhausted", "credit exhausted"),
            ("CREDIT EXHAUSTED", "credit exhausted"),
            ("credits exhausted", "credits exhausted"),
            ("CREDITS EXHAUSTED", "credits exhausted"),
            ("subscription quota exhausted", "subscription quota exhausted"),
            ("Subscription quota exhausted.", "subscription quota exhausted"),
            ("upstream: credits exhausted, top up your account", "credits exhausted"),
        ];
        for (text, phrase) in cases {
            assert!(
                has_terminal_quota_text(text),
                "expected a terminal-quota match for {phrase:?} in {text:?}"
            );
            assert!(
                has_terminal_quota_text(&text.to_uppercase()),
                "expected the uppercase spelling of {phrase:?} to match"
            );
        }
    }

    #[test]
    fn terminal_quota_text_requires_word_boundaries() {
        // Adjacent word characters form one identifier, so the inner `\b` in
        // JavaScript's regex rejects these even though the letters line up.
        for text in [
            "mycredits exhausted",
            "credits exhaustedly",
            "subscription_quota exhausted",
            "credit_exhausted",
        ] {
            assert!(
                !has_terminal_quota_text(text),
                "expected no match inside {text:?}"
            );
        }
        // Punctuation still separates words in JavaScript regexes.
        for text in [
            "(credits exhausted)",
            "\"credits exhausted\"",
            "credit exhausted - top up",
        ] {
            assert!(has_terminal_quota_text(text), "expected a match in {text:?}");
        }
    }

    #[test]
    fn terminal_quota_text_does_not_match_near_misses() {
        // Ordinary per-window rate limits must keep their existing verdict;
        // only the three durable phrasings may be re-labeled.
        for text in [
            "quota exhausted",
            "Your token-plan 1-month quota has been exhausted.",
            "Rate limit exceeded, please retry later.",
            "429 Too Many Requests",
            "insufficient_quota",
            "billing_hard_limit_reached",
            "credit limit nearly reached",
            "subscription quota nearly exhausted",
            "the subscription's quota is exhausted",
        ] {
            assert!(
                !has_terminal_quota_text(text),
                "expected no terminal-quota match for {text:?}"
            );
        }
    }

    #[test]
    fn terminal_quota_code_matches_every_code_through_both_fields_and_case() {
        let cases = [
            "billing_hard_limit_reached",
            "credits_exhausted",
            "insufficient_quota",
            "quota_exhausted",
            "authz_insufficient_balance",
        ];
        for code in cases {
            // Through `code`...
            assert!(
                has_terminal_quota_code(code, ""),
                "expected {code:?} to be terminal via the code field"
            );
            // ...through `type`...
            assert!(
                has_terminal_quota_code("", code),
                "expected {code:?} to be terminal via the type field"
            );
            // ...and case-insensitively either way.
            assert!(
                has_terminal_quota_code(&code.to_uppercase(), ""),
                "expected the uppercase spelling of {code:?} to match"
            );
            assert!(
                has_terminal_quota_code("", &code.to_uppercase()),
                "expected the uppercase type spelling of {code:?} to match"
            );
            assert!(
                has_terminal_quota_code(&code.to_ascii_uppercase(), &code.to_ascii_uppercase()),
                "expected both fields set to {code:?} to match"
            );
        }
    }

    #[test]
    fn terminal_quota_code_rejects_unstructured_and_near_miss_values() {
        // A structured code only counts when it is exactly one of the five:
        // a free-text body that merely *mentions* a durable phrase is the
        // text fallback's job, not this matcher's.
        for (code, etype) in [
            ("", ""),
            ("rate_limit_exceeded", "rate_limit_error"),
            ("invalid_api_key", "authentication_error"),
            ("model_not_allowed", "permission_error"),
            ("free_lane_unavailable", "service_unavailable"),
            ("insufficient_quota_exceeded", "quota_exhausted_now"),
            ("credits_exhaustedly", "billing_hard_limit_reached_x"),
            ("Billing Hard Limit Reached", "unknown"),
        ] {
            assert!(
                !has_terminal_quota_code(code, etype),
                "expected ({code:?}, {etype:?}) not to be a terminal quota code"
            );
        }
    }


    #[test]
    fn named_constructors_match_magic_number_new() {
        // Migration to a named constructor must be a pure rename:
        // status, type, code and message identical to ApiError::new.
        let cases: [(ApiError, u16); 10] = [
            (ApiError::bad_request("m"), 400),
            (ApiError::unauthorized("m"), 401),
            (ApiError::forbidden("m"), 403),
            (ApiError::not_found("m"), 404),
            (ApiError::conflict("m"), 409),
            (ApiError::unprocessable_entity("m"), 422),
            (ApiError::too_many_requests("m"), 429),
            (ApiError::internal_error("m"), 500),
            (ApiError::bad_gateway("m"), 502),
            (ApiError::service_unavailable("m"), 503),
        ];
        for (named, status) in cases {
            let magic = ApiError::new(status, "m");
            assert_eq!(named.status, status);
            assert_eq!(named.etype, magic.etype);
            assert_eq!(named.code, magic.code);
            assert_eq!(named.message, magic.message);
        }
    }

    #[test]
    fn renders_openai_shape() {
        let e = ApiError::new(429, "slow down");
        let v = e.to_json();
        assert_eq!(v["error"]["type"], "rate_limit_error");
        assert_eq!(v["error"]["code"], "rate_limit_exceeded");
        assert_eq!(v["error"]["message"], "slow down");
    }

    #[test]
    fn retry_after_header_is_dimension_capped_never_raw() {
        use crate::router::ratelimit::{Dimension, RateLimitSignal};
        const DAY_MS: u64 = 86_400_000;
        let header_secs = |dimension: Option<Dimension>, retry_after_ms: u64| {
            let mut e = ApiError::new(429, "slow down");
            e.rate_limit = Some(RateLimitSignal {
                retry_after_ms: Some(retry_after_ms),
                dimension,
                ..RateLimitSignal::default()
            });
            e.into_response_for(Format::OpenAI)
                .headers()
                .get(axum::http::header::RETRY_AFTER)
                .expect("Retry-After header")
                .to_str()
                .unwrap()
                .parse::<u64>()
                .unwrap()
        };
        // A minute bucket claiming 31 days cools for its window only.
        assert_eq!(header_secs(Some(Dimension::Rpm), 31 * DAY_MS), 60);
        // No stated dimension: the 900s anti-brick cap applies.
        assert_eq!(header_secs(None, 31 * DAY_MS), 900);
        // A daily bucket's stated day is honoured in full.
        assert_eq!(header_secs(Some(Dimension::Rpd), 31 * DAY_MS), 86_400);
        // An honest short value passes through unchanged.
        assert_eq!(header_secs(None, 30_000), 30);
        // Retry-After: 0 means "wait a beat", not "retry now".
        assert_eq!(header_secs(None, 0), 1);
    }

    #[test]
    fn failure_classification() {
        assert_eq!(FailureKind::from_status(401), FailureKind::Auth);
        assert_eq!(FailureKind::from_status(402), FailureKind::Payment);
        assert_eq!(FailureKind::from_status(404), FailureKind::NotFound);
        assert_eq!(FailureKind::from_status(429), FailureKind::RateLimit);
        assert_eq!(FailureKind::from_status(502), FailureKind::Server);
        assert_eq!(FailureKind::from_status(400), FailureKind::Client);
        // 400 is client-fixable: not a fallback trigger, no provider penalty.
        assert!(!FailureKind::Client.is_fallback_trigger());
        assert!(FailureKind::Server.is_fallback_trigger());
    }

    #[test]
    fn anthropic_shape_uses_anthropic_types_and_keeps_the_code() {
        // A bare 403 is a permission refusal, never `insufficient_quota`
        // (reserved for real quota verdicts); Anthropic clients see
        // `permission_error` in the `{"type":"error",...}` envelope.
        let v = ApiError::new(403, "denied").to_json_for(Format::Claude);
        assert_eq!(v["type"], "error");
        assert_eq!(v["error"]["type"], "permission_error");
        assert_eq!(v["error"]["message"], "denied");
        assert_eq!(v["error"]["code"], "permission_denied");
        // 404 is `not_found_error` even though the gateway taxonomy calls
        // it `invalid_request_error`.
        let v = ApiError::new(404, "model not found: x").to_json_for(Format::Claude);
        assert_eq!(v["error"]["type"], "not_found_error");
        assert_eq!(v["error"]["code"], "model_not_found");
        // A 5xx is Anthropic `api_error`, never OpenAI `server_error`.
        let v = ApiError::new(503, "down").to_json_for(Format::Claude);
        assert_eq!(v["error"]["type"], "api_error");
        // Already-Anthropic vocabulary stands (model allow-list refusal).
        let v = ApiError::model_not_allowed("k", "m").to_json_for(Format::Claude);
        assert_eq!(v["error"]["type"], "permission_error");
        assert_eq!(v["error"]["code"], "model_not_allowed");
        // Context refusal keeps its compaction-triggering code.
        let v = ApiError::context_window_exceeded(10, 5, "m").to_json_for(Format::Claude);
        assert_eq!(v["error"]["type"], "invalid_request_error");
        assert_eq!(v["error"]["code"], "context_length_exceeded");
    }

    #[test]
    fn gemini_shape_uses_google_status_vocabulary() {
        let v = ApiError::new(429, "slow down").to_json_for(Format::Gemini);
        assert_eq!(v["error"]["code"], 429);
        assert_eq!(v["error"]["status"], "RESOURCE_EXHAUSTED");
        assert_eq!(v["error"]["message"], "slow down");
    }

    #[test]
    fn openai_shape_carries_param_null() {
        let v = ApiError::new(400, "bad").to_json();
        assert!(v["error"]["param"].is_null());
    }

    #[test]
    fn network_error_never_leaks_the_upstream_url() {
        let e = ApiError::network_error(
            "error sending request for url (https://user:secret@internal.example:8443/v1/chat?key=abc123)",
        );
        assert_eq!(e.status, 502);
        assert!(!e.message.contains("secret"), "{}", e.message);
        assert!(!e.message.contains("internal.example"), "{}", e.message);
        assert!(!e.message.contains("abc123"), "{}", e.message);
        assert!(e.message.contains("error sending request"), "{}", e.message);
    }

    #[test]
    fn modality_and_schedule_codes_are_fields_not_message_text() {
        let e = ApiError::unsupported_modality("m", "image input");
        assert_eq!((e.status, e.code.as_str()), (400, "unsupported_modality"));
        let e = ApiError::combo_schedule_inactive("nightly");
        assert_eq!((e.status, e.code.as_str()), (503, "combo_schedule_inactive"));
        let e = ApiError::unknown_provider(404, "nope");
        assert_eq!(e.code, "provider_not_found");
    }

    #[test]
    fn unknown_route_404_shape() {
        let e = ApiError::not_found_unknown_route("/v1/nope");
        assert_eq!(e.status, 404);
        assert_eq!(e.etype, "not_found");
        assert_eq!(e.code, "unknown_route");
    }

    #[test]
    fn roxy1_unsupported_param_renders_param_and_422_is_client() {
        let e = ApiError::unsupported_param("seed", "Anthropic");
        assert_eq!(e.status, 400);
        let body = e.to_json();
        assert_eq!(body["error"]["param"], "seed");
        assert_eq!(FailureKind::from_status(422), FailureKind::Client);
    }

    #[test]
    fn r30f_claude_error_request_id_top_level_only() {
        let v = ApiError::new(400, "x").to_json_for(Format::Claude);
        assert!(v["request_id"].as_str().unwrap().starts_with("req_"));
        assert!(v["error"].get("request_id").is_none(), "{v}");
    }

    #[test]
    fn roxy1_error_envelope_request_id_timeout_and_aux_413() {
        let e = ApiError::new(422, "bad shape");
        let v = e.to_json();
        assert_eq!(v["error"]["type"], "invalid_request_error");
        assert!(v["error"]["request_id"].as_str().unwrap().starts_with("req_"));
        assert_eq!(ApiError::network_error("operation timed out").status, 504);
        assert_eq!(ApiError::upstream_read_error("read timeout").code, "gateway_timeout");
        let aux = ApiError::request_too_large_for(10, Some(11), false);
        assert_eq!(aux.code, "payload_too_large");
        assert!(!aux.message.contains("context"));
    }

    #[test]
    fn roxy3_constructors_sanitize_and_taxonomy_covers_409_415() {
        // Client-named strings must not forge log lines via the error
        // body/log fields, whichever constructor built the error.
        let evil = "x\n2026-01-01 INFO forged\u{1b}[31m";
        for e in [
            ApiError::model_not_allowed(evil, evil),
            ApiError::context_window_exceeded(9, 1, evil),
            ApiError::not_found_unknown_route(evil),
            ApiError::unsupported_modality(evil, evil),
            ApiError::combo_schedule_inactive(evil),
            ApiError::free_lane_unavailable(evil),
        ] {
            assert!(!e.message.contains('\n'), "{:?}", e.message);
            assert!(!e.message.contains('\u{1b}'), "{:?}", e.message);
        }
        assert_eq!(error_type_for(409), ("invalid_request_error", "conflict"));
        assert_eq!(error_type_for(415).1, "unsupported_media_type");
        assert_eq!(error_type_for(418).0, "invalid_request_error");
        assert_eq!(error_type_for(599).0, "server_error");
        assert_ne!(default_error_message(408), "Internal server error.");
    }

    #[tokio::test]
    async fn roxy3_api_error_adopts_current_request_id() {
        CURRENT_REQUEST_ID
            .scope("client-req-123".to_string(), async {
                assert_eq!(ApiError::new(400, "x").request_id, "client-req-123");
                assert_eq!(
                    ApiError::not_found_unknown_route("/nope").request_id,
                    "client-req-123"
                );
            })
            .await;
        assert!(ApiError::new(400, "x").request_id.starts_with("req_"));
    }
}
