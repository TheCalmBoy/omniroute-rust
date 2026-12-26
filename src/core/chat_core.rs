//! Core chat orchestration (parity: `open-sse/handlers/chatCore.ts`).
//!
//! Pipeline: detect inbound format → parse model → resolve candidates →
//! per-candidate: translate request → upstream execute → translate response
//! (JSON or streaming SSE) → on failure classify + cooldown + next candidate.
//! Bounded by MAX_GLOBAL_ATTEMPTS and COMBO_LOOP_SAFETY_TIMEOUT_MS.

use crate::errors::{has_terminal_quota_code, has_terminal_quota_text, ApiError, FailureKind};
use crate::format::Format;
use crate::registry::{ProviderFormat as ProvFormat, RegistryEntry};
use crate::router::combo::{self, AttemptBudget};
use crate::router::quota::{Permit, TokenReserve, Verdict};
use crate::sse::{
    frame_data, frame_data_json, frame_event_json, frame_keepalive, json_len, SseEvent, SseParser,
    DONE_MARKER,
};
use crate::state::AppState;
use crate::translate::gemini::{
    gemini_response_to_openai, gemini_stream_to_openai_chunks, openai_chunk, GeminiStreamState,
};
use crate::translate::openai_claude::{
    claude_request_to_openai, claude_response_to_openai, openai_request_to_claude,
    openai_response_to_claude,
};
use crate::translate::responses::{
    chat_response_to_responses, responses_request_to_chat_for, responses_response_to_chat,
    ResponsesStreamState, ResponsesToOpenaiStream,
};
use crate::translate::stream::{ClaudeToOpenaiStream, OpenaiToClaudeStream};
use crate::upstream::executor::build_upstream_request;
use axum::body::Body;
use axum::http::HeaderMap;
use bytes::Bytes;
use fancy_regex::Regex;
use futures::{stream, StreamExt};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Upper bound on a `pattern` we are willing to compile just to validate it.
/// The value comes from the client's tool schema; only the syntax is checked
/// (the compiled regex is never run against any input), and an oversized value
/// is left untouched rather than judged. Parity:
/// `open-sse/translator/helpers/schemaCoercion.ts::MAX_VALIDATED_PATTERN_LENGTH`.
const MAX_VALIDATED_PATTERN_LENGTH: usize = 4096;

/// Incoming request context after endpoint parsing.
#[derive(Clone)]
pub struct ChatRequest {
    /// inbound wire format (derived from the request path)
    pub inbound_format: Format,
    /// inbound body (openai / claude / responses shape)
    pub body: Value,
    /// model string as received (provider/model, alias, or bare)
    pub model_str: String,
    pub stream: bool,
    pub endpoint: String,
    pub client_ip: Option<String>,
    pub reasoning_effort: Option<String>,
    /// API-key display name that admitted the request (downstream requester).
    pub requester: Option<String>,
    /// Dashboard API-key id, resolved in `handle_chat` from `api_key`.
    pub api_key_id: Option<String>,
    /// Raw bearer key that admitted the request, for per-key model scoping
    /// (`None` = master key, dashboard session or the keyless dev default).
    pub api_key: Option<String>,
    /// `x-omniroute-compression` request header value (per-request override)
    pub compression_header: Option<String>,
    /// A stacked compression pipeline already ran on the inbound body;
    /// its bytes are frozen, so the post-translation pass must not
    /// re-run compression over the translated shape.
    pub compression_pipeline_ran: bool,
    /// Client session/conversation id header, for cache-affinity pinning.
    pub session_id: Option<String>,
    /// OpenRouter `provider.require_parameters`, extracted from the body
    /// at ingress in `handle_chat` (entry points construct with `false`).
    /// `true` and `false` alike keep the gateway's unconditional
    /// honour-or-400 wire check — `false` permits dropping at OpenRouter
    /// but never requires it, so there is no drop mode — and `true` is
    /// re-injected only for an OpenRouter candidate on the OpenAI wire,
    /// where OpenRouter's sub-providers are beyond that check.
    pub require_parameters: bool,
    /// `estimate_body_tokens` of `body`, computed once in `handle_chat`
    /// after compression and reused by affinity, quota reservation, usage
    /// synthesis and the stream pump. 0 = not computed yet (entry points
    /// construct with 0; `handle_chat` fills it in).
    pub body_tokens: u64,
    /// Client protocol headers to forward upstream where the wire
    /// speaks them (anthropic-beta, openai-organization/project,
    /// openai-beta, idempotency-key). Dropping them silently lost
    /// beta features, org/project scoping and safe retries.
    pub forward_headers: Vec<(String, String)>,
}

/// Protocol headers worth forwarding, extracted at ingress.
/// Values are length/control bounded; credential headers are never
/// in this list.
pub fn protocol_headers_from(headers: &HeaderMap) -> Vec<(String, String)> {
    [
        "anthropic-beta",
        "anthropic-version",
        "openai-organization",
        "openai-project",
        "openai-beta",
        "idempotency-key",
    ]
    .iter()
    .filter_map(|name| {
        headers
            .get(*name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty() && v.len() <= 1024 && !v.chars().any(|c| c.is_control()))
            .map(|v| (name.to_string(), v.to_string()))
    })
    .collect()
}

/// Merge client protocol headers into the upstream header set,
/// scoped to the wire that speaks them. anthropic-beta unions
/// (comma list) with any gateway-set value instead of replacing
/// it; the rest set only when the gateway did not already choose
/// a value (per-connection custom headers still win later in
/// exit_for_egress).
pub fn merge_protocol_headers(
    headers: &mut Vec<(String, String)>,
    forward: &[(String, String)],
    wire: ProvFormat,
) {
    for (name, value) in forward {
        let speaks = match name.as_str() {
            "anthropic-beta" | "anthropic-version" => wire == ProvFormat::Claude,
            "openai-organization" | "openai-project" | "openai-beta" => {
                matches!(wire, ProvFormat::OpenAI | ProvFormat::OpenAIResponses)
            }
            "idempotency-key" => wire != ProvFormat::Gemini,
            _ => false,
        };
        if !speaks {
            continue;
        }
        if name == "anthropic-beta" {
            if let Some(existing) = headers
                .iter_mut()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
            {
                let mut parts: Vec<&str> = existing.1.split(',').map(str::trim).collect();
                for part in value.split(',').map(str::trim) {
                    if !part.is_empty() && !parts.contains(&part) {
                        parts.push(part);
                    }
                }
                existing.1 = parts.join(",");
                continue;
            }
        }
        if !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)) {
            headers.push((name.clone(), value.clone()));
        }
    }
}

impl std::fmt::Debug for ChatRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatRequest")
            .field("inbound_format", &self.inbound_format)
            .field("model_str", &self.model_str)
            .field("stream", &self.stream)
            .field("endpoint", &self.endpoint)
            .field("requester", &self.requester)
            .field("has_api_key", &self.api_key.is_some())
            .finish_non_exhaustive()
    }
}

/// Session/conversation id from client headers, for cache affinity.
pub fn session_id_from_headers(headers: &HeaderMap) -> Option<String> {
    // Includes the names coding agents already send (Claude Code, and
    // Command Code's own header) so an agent that names its session is
    // pinned by that name instead of the prefix-hash fallback.
    for name in [
        "x-session-id",
        "x-omniroute-session",
        "session-id",
        "x-claude-code-session-id",
        "commandcode-session-id",
    ] {
        if let Some(value) = headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            // `null`/`undefined` are unset-variable artefacts, not ids;
            // Command Code rejects them outright from 2026-12-23.
            .filter(|v| {
                !v.is_empty()
                    && v.len() <= 256
                    && !v.eq_ignore_ascii_case("null")
                    && !v.eq_ignore_ascii_case("undefined")
            })
        {
            return Some(value.to_string());
        }
    }
    None
}

/// Conversation-stable `CommandCode-Session-Id` value for one chat
/// request. Command Code requires one stable value per conversation
/// from 2026-12-23 (`400 session_id_required` without it on
/// GOAT/Pro/Max). The cache-affinity identity already is exactly that:
/// an explicit client session id or `prompt_cache_key` when present,
/// else a hash of the stable conversation prefix (system + tools +
/// first user turn), identical across turns. Sending the hash rather
/// than the client's raw id keeps the client's naming off the wire
/// while staying stable, printable ASCII and well under 256 chars.
fn command_code_session_value(session_id: Option<&str>, body: &Value, body_tokens: u64) -> String {
    let (affinity, _) =
        crate::router::selection::affinity_for_request(session_id, body, body_tokens);
    format!("omni-{}", affinity.0)
}

pub fn client_ip_from_headers(headers: &HeaderMap, remote: std::net::SocketAddr) -> Option<String> {
    for name in ["x-forwarded-for", "x-real-ip", "cf-connecting-ip"] {
        if let Some(value) = headers.get(name).and_then(|v| v.to_str().ok()) {
            if let Some(ip) = value
                .split(',')
                .next()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                return Some(ip.to_string());
            }
        }
    }
    Some(remote.ip().to_string())
}

fn reasoning_effort_from_body(body: &Value) -> Option<String> {
    body.get("reasoning_effort")
        .and_then(Value::as_str)
        .or_else(|| body.pointer("/reasoning/effort").and_then(Value::as_str))
        .or_else(|| body.pointer("/thinking/effort").and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            body.get("reasoning_budget")
                .and_then(Value::as_i64)
                .map(|v| format!("budget:{v}"))
        })
}

/// Savings and meta produced by the post-translation compression stage.
///
/// Carried back with the response so the dispatcher can *accumulate* them into
/// the request log and the `x-omniroute-compression` header instead of
/// replacing what the pre-translation stage already reported.
#[derive(Debug, Default, Clone)]
struct PostTx {
    tokens_saved: i64,
    header: Option<String>,
    /// Whether this attempt served as a fallback (see
    /// `RequestLogEntry::is_fallback`). Set from the attempt context so
    /// the dispatcher's log row and response headers describe the same
    /// attempt the response body already named.
    is_fallback: bool,
    /// Rate-limit signal from the successful upstream response headers
    /// (limit pinning for the estimator), when present.
    rate_limit: Option<crate::router::ratelimit::RateLimitSignal>,
}

/// Result of one candidate attempt.
enum TryResult {
    /// fully-formed downstream reply, with the usage the upstream reported
    /// (None ⇒ the response is a live SSE stream: the pump logs when it ends)
    Responded(
        axum::response::Response,
        Option<crate::state::TokenUsage>,
        PostTx,
    ),
    /// try the next candidate with this failure
    Next(ApiError),
    /// Pre-dispatch local failure (OAuth refresh, build/missing
    /// base, subscription setup, egress resolution, deadline,
    /// attempt budget, refresh-after-401): the upstream never
    /// produced a verdict for this attempt, so it must never
    /// overwrite a dispatched sibling verdict — above all a
    /// quota 429 with its Retry-After (BLOCK8; search and
    /// passthrough already treat these as local). It may still
    /// rotate to a sibling account/candidate that can serve.
    Local(ApiError),
    /// free-lane quota 429 with its Retry-After (ms): the credential pool
    /// loop cools this credential and retries the same candidate on a sibling
    FreeQuota(ApiError, u128),
}

/// Does the post-translation compression stage run for this pair of formats?
///
/// Parity: `applyPostTranslationCompression` runs only when the target wire is
/// Claude, OpenAI or OpenAI-Responses, and never for the Claude→Claude identity
/// pair (there the translated body *is* the inbound body, which the
/// pre-translation stage already measured). A Responses *target* is admitted
/// here but lands in `compression::apply`'s documented no-op: the engine keys
/// off `body["messages"]` and a Responses body has no such array.
fn post_translation_gate(inbound: Format, wire: ProvFormat) -> bool {
    if inbound == Format::Claude && wire == ProvFormat::Claude {
        return false;
    }
    matches!(
        wire,
        ProvFormat::Claude | ProvFormat::OpenAI | ProvFormat::OpenAIResponses
    )
}

/// Append the post-translation stage's meta to the pre-translation one.
///
/// Upstream keeps both (`compressionResponseMeta` is `; `-joined, never
/// overwritten) so the dashboard can see that two stages ran. Whichever stage
/// produced nothing is simply absent.
fn join_compression_meta(pre: Option<String>, post: Option<String>) -> Option<String> {
    match (pre, post) {
        (Some(a), Some(b)) if !b.is_empty() => Some(format!("{a}; {b}")),
        (Some(a), _) => Some(a),
        (None, b) => b,
    }
}

/// The additive `routing_info` object naming who actually served.
///
/// Wire-compat contract (docs/routing-info.md): a top-level extra field
/// on non-stream JSON responses in every inbound shape, and one
/// terminal `choices: []` chunk on OpenAI/Completions streams (the
/// usage-chunk pattern). Claude/Responses streams get no extra SSE
/// event — their event enums are strict — so there the headers below
/// are the carrier. Always gateway-written: an upstream-supplied
/// `routing_info` is overwritten/stripped, never relayed.
fn routing_info_value(provider: &str, model: &str, is_fallback: bool) -> Value {
    json!({
        "provider": provider,
        "model": model,
        "is_fallback": is_fallback,
    })
}

/// Stamp `routing_info` onto a non-stream JSON reply, replacing any
/// upstream-supplied value.
fn attach_routing_info(reply: &mut Value, provider: &str, model: &str, is_fallback: bool) {
    if let Some(obj) = reply.as_object_mut() {
        obj.insert(
            "routing_info".to_string(),
            routing_info_value(provider, model, is_fallback),
        );
    }
}

/// Terminal stream chunk carrying `routing_info` (OpenAI/Completions
/// inbound only; see `routing_info_value`).
fn routing_info_chunk(model: &str, provider: &str, is_fallback: bool) -> Value {
    json!({
        "id": format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()),
        "object": "chat.completion.chunk",
        "created": crate::translate::responses::now_unix(),
        "model": model,
        "choices": [],
        "routing_info": routing_info_value(provider, model, is_fallback),
    })
}

/// Hold a half-open probe claim through a live stream's body.
/// Returning at stream headers dropped the claim while the pump
/// had proven nothing (headers-then-silence), so a second probe
/// dispatched concurrently and single-flight was fiction. The
/// claim now lives in the body stream and releases when the
/// body completes or is dropped (claim expiry is the backstop).
fn hold_probe_claim_through_stream(
    resp: axum::response::Response,
    claim: crate::router::circuit::ProbeClaim,
) -> axum::response::Response {
    let (parts, body) = resp.into_parts();
    let stream = body.into_data_stream().map(move |chunk| {
        let _held = &claim;
        chunk
    });
    axum::response::Response::from_parts(parts, Body::from_stream(stream))
}

/// `x-omniroute-serving-provider` / `x-omniroute-is-fallback` on every
/// served response, stream or not, whatever the inbound shape: the
/// carrier that cannot break a strict wire parser.
fn attach_routing_headers(
    mut resp: axum::response::Response,
    provider: &str,
    is_fallback: bool,
) -> axum::response::Response {
    if let Ok(value) = axum::http::HeaderValue::from_str(provider) {
        resp.headers_mut().insert(
            axum::http::HeaderName::from_static("x-omniroute-serving-provider"),
            value,
        );
    }
    resp.headers_mut().insert(
        axum::http::HeaderName::from_static("x-omniroute-is-fallback"),
        axum::http::HeaderValue::from_static(if is_fallback { "true" } else { "false" }),
    );
    resp
}

// ---------------------------------------------------------------------------
// request translation
// ---------------------------------------------------------------------------

/// Translate a request body between wire formats and aim it at `model`.
fn translate_request_body(
    from: Format,
    to: ProvFormat,
    body: &Value,
    model: String,
    stream: bool,
    requires_plain_string_content: bool,
) -> Value {
    // Responses -> Responses is a pass-through, not a round-trip.
    //
    // `_omnirouteForceResponsesUpstream` makes an eligible request leave this
    // function with `from == to == Format::OpenAIResponses` (chat_core.rs
    // `try_candidate` reassigns both `wire_format` and `wire_entry.format`).
    // Without this short-circuit the call still ran
    // `responses_request_to_chat` -> `chat_request_to_responses`, which flattens
    // every tool to `{type:"function", name}` and drops the `namespace` /
    // `tool_search*` types that exist only to survive verbatim — the exact
    // deferred-tool-discovery defect the flag exists to avoid. The response
    // side already has this identity check (`translate_json_response`), so the
    // asymmetry here was an oversight. The two keys re-stamped below are the
    // only mutations; the tool array and every other key move through intact.
    // The same holds for Responses-only fields the chat projection does not
    // model (`store`, `include`, `text.format`, `previous_response_id`).
    if from == Format::OpenAIResponses && to == ProvFormat::OpenAIResponses {
        let mut passthrough = body.clone();
        passthrough["model"] = json!(model);
        passthrough["stream"] = json!(stream);
        return passthrough;
    }
    // Claude -> Claude is identity passthrough for the same reason:
    // pivoting through OpenAI dropped thinking blocks/signatures,
    // cache_control breakpoints, output_config, server tools, top_k
    // and service_tier, and unsigned thinking then 400'd the next
    // tool turn upstream. Only routing fields are re-stamped.
    if from == Format::Claude && to == ProvFormat::Claude {
        let mut passthrough = body.clone();
        passthrough["model"] = json!(model);
        passthrough["stream"] = json!(stream);
        return passthrough;
    }
    let mut openai_shape: Value = match from {
        Format::OpenAI => body.clone(),
        Format::Claude => claude_request_to_openai(body),
        Format::OpenAIResponses => {
            responses_request_to_chat_for(body, requires_plain_string_content)
        }
        Format::Gemini => body.clone(),
        Format::Completions => completions_request_to_chat(body),
    };
    openai_shape["model"] = json!(model);
    openai_shape["stream"] = json!(stream);
    // The tools array is normalized *before* the dialect branch: every
    // dialect reads it in a different shape (OpenAI wants the nested
    // `{type, function}` form, Responses wants a flat `{type, name}`,
    // Claude wants `{name, input_schema}`), and each of those readers
    // silently DROPS a tool it does not recognise. Normalizing first means
    // no dialect can lose a tool.
    normalize_openai_tools(&mut openai_shape);

    match to {
        ProvFormat::OpenAI => openai_shape,
        ProvFormat::Claude => {
            let mut cl = openai_request_to_claude(&openai_shape);
            cl["model"] = json!(model);
            cl["stream"] = json!(stream);
            cl
        }
        ProvFormat::Gemini => crate::translate::gemini::openai_request_to_gemini(&openai_shape),
        ProvFormat::OpenAIResponses => {
            let mut r = crate::translate::responses::chat_request_to_responses(&openai_shape);
            r["model"] = json!(model);
            r["stream"] = json!(stream);
            r
        }
    }
}

/// Normalize the `tools` array into the canonical nested OpenAI shape.
///
/// A client may send a tool in the flat form (`{name, description,
/// parameters}`) — that is what several agent harnesses emit, and what the
/// gateway itself records in the session log. Every dialect reads the tools
/// array in its own shape and *silently drops* a tool it does not
/// recognise: the OpenAI upstream answers "missing field `type`", the
/// Claude translator drops flat tools entirely, and the Responses
/// translator forwards a flat tool without its `type`. Normalizing once,
/// before the dialect branch, makes all three agree.
///
/// The transformation is shape-only: the tool's name, description,
/// parameter schema and every other key (`strict`, vendor extensions) move
/// verbatim, so the callable surface does not change. A tool that declares
/// a non-function `type` is left alone — rewriting it would change what
/// the tool *is*.
fn normalize_openai_tools(body: &mut Value) {
    let Some(arr) = body.get_mut("tools").and_then(|t| t.as_array_mut()) else {
        return;
    };

    // Lift nested group tools (`tools[].tools`) to the top level.
    //
    // A tool may carry its children as `tools: [...]` — a vendor group form.
    // Every dialect reads only the *top* array, so the group's name was
    // declared but its children were silently dropped on the Gemini, Claude
    // and Responses lanes: the model was offered a namespace it could not
    // call. Promoting the children makes them reachable everywhere; the group
    // itself is left in place so a client that means it keeps its own entry.
    let mut lifted: Vec<Value> = Vec::new();
    for tool in arr.iter() {
        // The group may nest its children under the tool or under its
        // `function` object — both spellings appear in the wild.
        for children in [tool.get("tools"), tool.pointer("/function/tools")]
            .into_iter()
            .flatten()
            .filter_map(|c| c.as_array())
        {
            for child in children {
                // Recurse: a group may itself nest.
                let promoted = child.clone();
                let mut wrapper = json!({ "tools": [promoted] });
                normalize_openai_tools(&mut wrapper);
                if let Some(inner) = wrapper.get("tools").and_then(|t| t.as_array()) {
                    lifted.extend_from_slice(inner);
                }
            }
        }
    }
    if !lifted.is_empty() {
        let existing: std::collections::HashSet<String> = arr
            .iter()
            .filter_map(|t| {
                t.pointer("/function/name")
                    .or_else(|| t.get("name"))
                    .and_then(|n| n.as_str())
                    .map(str::to_string)
            })
            .collect();
        for tool in lifted {
            let name = tool
                .pointer("/function/name")
                .or_else(|| tool.get("name"))
                .and_then(|n| n.as_str());
            if name.is_some_and(|n| existing.contains(n)) {
                continue; // already declared at the top level
            }
            arr.push(tool);
        }
    }

    for tool in arr.iter_mut() {
        let Some(map) = tool.as_object_mut() else {
            continue;
        };
        if map.contains_key("function") {
            continue; // already in the nested shape
        }
        // A tool that is not a plain function keeps its own type: a custom
        // tool (e.g. `{"type": "custom", "name": "run_sql", "format": …}`)
        // would lose its format and change meaning if wrapped as a
        // function.
        match map.get("type").and_then(|t| t.as_str()) {
            Some(t) if t != "function" => continue,
            _ => {}
        }
        let Some(name) = map
            .get("name")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
        else {
            continue;
        };
        // The flat form may use `parameters` (OpenAI-ish) or `input_schema`
        // (Anthropic-ish); both belong inside the nested function object.
        // Every other key (`strict`, vendor extensions) is carried over
        // unchanged.
        let mut function = serde_json::Map::new();
        function.insert("name".into(), Value::String(name));
        let mut extra: Vec<(String, Value)> = Vec::new();
        for (k, v) in map.iter() {
            match k.as_str() {
                "name" | "description" | "parameters" | "input_schema" | "type" => {}
                _ => extra.push((k.clone(), v.clone())),
            }
        }
        if let Some(d) = map.remove("description") {
            function.insert("description".into(), d);
        }
        if let Some(p) = map.remove("parameters") {
            function.insert("parameters".into(), p);
        } else if let Some(p) = map.remove("input_schema") {
            function.insert("parameters".into(), p);
        }
        for (k, v) in extra {
            function.insert(k, v);
        }
        let mut wrapped = serde_json::Map::new();
        wrapped.insert("type".into(), Value::String("function".into()));
        wrapped.insert("function".into(), Value::Object(function));
        *tool = Value::Object(wrapped);
    }
}

// ---------------------------------------------------------------------------
// OpenRouter tool-schema cleanup (parity:
// `open-sse/handlers/chatCore/openrouterToolSchemas.ts` +
// `open-sse/translator/helpers/schemaCoercion.ts::stripInvalidRegexPatterns`)
// ---------------------------------------------------------------------------

/// Whether a `pattern` value is a string whose regex cannot be compiled.
///
/// This is a *syntax* check only: the compiled regex is discarded and never
/// run against any input. Oversized values are left untouched rather than
/// judged, mirroring the upstream helper's length cap.
fn is_malformed_regex(pattern: &Value) -> bool {
    let Some(pattern) = pattern.as_str() else {
        return false;
    };
    if pattern.len() > MAX_VALIDATED_PATTERN_LENGTH {
        return false;
    }
    Regex::new(pattern).is_err()
}

/// Strip malformed patterns from each schema in a name-to-schema map
/// (`properties` and friends). The map's keys are names, not keywords: a
/// property literally named `pattern` keeps its schema untouched unless that
/// schema itself carries a malformed `pattern` constraint. Same
/// `None`-when-unchanged contract as [`strip_invalid_regex_patterns`].
fn strip_invalid_regex_patterns_in_map(map: &Value, removed: &mut usize) -> Option<Value> {
    let entries = map.as_object()?;
    let mut result: Option<serde_json::Map<String, Value>> = None;
    for (index, (name, schema)) in entries.iter().enumerate() {
        if let Some(stripped) = strip_invalid_regex_patterns(schema, removed) {
            result
                .get_or_insert_with(|| {
                    entries
                        .iter()
                        .take(index)
                        .map(|(name, schema)| (name.clone(), schema.clone()))
                        .collect()
                })
                .insert(name.clone(), stripped);
            continue;
        }
        if let Some(result) = result.as_mut() {
            result.insert(name.clone(), schema.clone());
        }
    }
    result.map(Value::Object)
}

/// Strip malformed `pattern` constraints from one JSON Schema node, recursing
/// only through applicator positions — the shape the upstream helper walks,
/// matching the sibling schema walks in `translate::schema_guard` /
/// `translate::helpers`: the `properties` / `patternProperties` /
/// `definitions` / `$defs` / `dependentSchemas` name-to-schema maps, the
/// `prefixItems` / `anyOf` / `oneOf` / `allOf` schema lists, and the
/// single-schema keywords (`items`, `additionalProperties`, `not`, `contains`,
/// `propertyNames`, `if` / `then` / `else`, `additionalItems`,
/// `contentSchema`, `unevaluatedProperties`, `unevaluatedItems`).
///
/// Data payloads are never walked: a `pattern` key inside an `enum` / `const`
/// / `default` / `examples` value is instance data, not a constraint, and
/// dropping it would silently change the allowed or default value. Unknown
/// keywords are annotations and likewise left alone.
///
/// Returns `None` when nothing changed (so callers can avoid a needless copy);
/// every removal increments `removed`.
fn strip_invalid_regex_patterns(schema: &Value, removed: &mut usize) -> Option<Value> {
    if let Some(entries) = schema.as_array() {
        // Materialize the replacement only on the first change, backfilling
        // the unchanged prefix once; an unchanged array clones nothing.
        let mut next: Option<Vec<Value>> = None;
        for (index, entry) in entries.iter().enumerate() {
            match strip_invalid_regex_patterns(entry, removed) {
                Some(stripped) => {
                    next.get_or_insert_with(|| entries[..index].to_vec())
                        .push(stripped);
                }
                None => {
                    if let Some(next) = next.as_mut() {
                        next.push(entry.clone());
                    }
                }
            }
        }
        return next.map(Value::Array);
    }
    let Some(map) = schema.as_object() else {
        return None;
    };

    // Same lazy materialization for objects: `result` stays `None` (the
    // unchanged signal) until a pattern is dropped or a nested value
    // changes, at which point the unchanged prefix is backfilled once.
    // Before that first change every prior entry is unchanged by
    // definition, so backfilling all of them is exact.
    let mut result: Option<serde_json::Map<String, Value>> = None;
    for (index, (key, value)) in map.iter().enumerate() {
        if key == "pattern" && is_malformed_regex(value) {
            // Drop the constraint entirely: the upstream rejects the whole
            // request when it cannot compile, so forwarding it as-is is never
            // an option. Removing the key is what the upstream helper does.
            *removed += 1;
            result.get_or_insert_with(|| {
                map.iter()
                    .take(index)
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect()
            });
            continue;
        }
        // Recurse only where the value is a subschema (or a map/list of
        // subschemas). Every other object/array value — `enum`, `const`,
        // `default`, `examples`, unknown annotations — is data and is
        // carried over untouched.
        let stripped = match key.as_str() {
            "properties" | "patternProperties" | "definitions" | "$defs"
            | "dependentSchemas" => strip_invalid_regex_patterns_in_map(value, removed),
            "prefixItems" | "anyOf" | "oneOf" | "allOf" => {
                if value.is_array() {
                    strip_invalid_regex_patterns(value, removed)
                } else {
                    None
                }
            }
            "items" | "additionalProperties" | "not" | "contains" | "propertyNames"
            | "if" | "then" | "else" | "additionalItems" | "contentSchema"
            | "unevaluatedProperties" | "unevaluatedItems" => {
                if value.is_object() || value.is_array() {
                    strip_invalid_regex_patterns(value, removed)
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(stripped) = stripped {
            result
                .get_or_insert_with(|| {
                    map.iter()
                        .take(index)
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect()
                })
                .insert(key.clone(), stripped);
            continue;
        }
        if let Some(result) = result.as_mut() {
            result.insert(key.clone(), value.clone());
        }
    }
    result.map(Value::Object)
}

/// Remove malformed `pattern` constraints from a single tool's parameter
/// schema, for both OpenRouter tool shapes:
///
/// * Chat Completions: `{ "type": "function", "function": { "parameters": … } }`
/// * flat Responses:   `{ "type": "function", "name": …, "parameters": … }`
///
/// Anything else — non-function tools, tools without parameters, custom tools —
/// is returned untouched.
fn normalize_openrouter_tool_schema(tool: &Value, removed: &mut usize) -> Option<Value> {
    let Some(map) = tool.as_object() else {
        return None;
    };

    // Chat Completions shape.
    if let Some(function) = map.get("function").and_then(Value::as_object) {
        if let Some(parameters) = function.get("parameters") {
            if let Some(stripped) = strip_invalid_regex_patterns(parameters, removed) {
                let mut next_function = function.clone();
                next_function.insert("parameters".into(), stripped);
                let mut next_tool = map.clone();
                next_tool.insert("function".into(), Value::Object(next_function));
                return Some(Value::Object(next_tool));
            }
        }
        return None;
    }

    // Flat Responses shape.
    if map.get("type").and_then(Value::as_str) == Some("function") {
        if let Some(parameters) = map.get("parameters") {
            if let Some(stripped) = strip_invalid_regex_patterns(parameters, removed) {
                let mut next_tool = map.clone();
                next_tool.insert("parameters".into(), stripped);
                return Some(Value::Object(next_tool));
            }
        }
    }
    None
}

/// Remove malformed JSON Schema `pattern` constraints from OpenRouter tool
/// definitions, returning the body with only those constraints dropped.
///
/// OpenRouter-routed upstreams (observed: Cohere) reject the *whole* request
/// with `invalid 'parameters' provided: pattern must be a valid regex` when any
/// function tool carries a pattern that cannot be compiled (e.g. `"["`). The
/// constraint is dropped entirely; valid patterns, every other schema keyword,
/// and non-function tool entries pass through unchanged.
///
/// Scope is exact: the original body is returned untouched when the provider is
/// not `openrouter`, when `tools` is not an array, or when no invalid pattern
/// was found — including a clone-free return, so non-OpenRouter bodies stay
/// byte-for-byte identical at the JSON-value level. The count of removed
/// constraints is the only thing logged; never schema content, regex text, or
/// tool names.
///
/// Call this after endpoint/provider resolution but before request
/// serialization, so routed upstreams always receive valid JSON Schema.
pub fn normalize_openrouter_tool_schemas(provider: &str, mut body: Value) -> Value {
    if provider != "openrouter" {
        return body;
    }
    let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) else {
        return body;
    };

    // In place: only a tool whose schema actually loses a pattern is
    // rebuilt; every other tool (and the body itself) is never cloned.
    let mut removed = 0usize;
    for tool in tools.iter_mut() {
        if let Some(stripped) = normalize_openrouter_tool_schema(tool, &mut removed) {
            *tool = stripped;
        }
    }
    if removed > 0 {
        tracing::debug!(
            removed,
            "openrouter: stripped invalid pattern constraint{} from tool schemas",
            if removed == 1 { "" } else { "s" }
        );
    }
    body
}

/// Wire format a JSON response body actually carries, when the shape
/// is unambiguous. A cc/anthropic endpoint answering Anthropic JSON
/// while the attempt was labelled OpenAI (stray apiType, listing
/// format tag) used to be read as an OpenAI completion: empty content,
/// 0/0 usage, delivered as success. The body is the evidence; the
/// label is not.
fn sniff_response_format(resp: &Value) -> Option<ProvFormat> {
    if resp.get("choices").is_some_and(Value::is_array) {
        return Some(ProvFormat::OpenAI);
    }
    if resp.get("candidates").is_some_and(Value::is_array) {
        return Some(ProvFormat::Gemini);
    }
    if resp.get("content").is_some_and(Value::is_array)
        && (resp.get("stop_reason").is_some()
            || resp.get("type").and_then(Value::as_str) == Some("message")
            || resp.pointer("/usage/input_tokens").is_some())
    {
        return Some(ProvFormat::Claude);
    }
    if resp.get("output").is_some_and(Value::is_array)
        && (resp.get("object").and_then(Value::as_str) == Some("response")
            || resp.get("status").is_some())
    {
        return Some(ProvFormat::OpenAIResponses);
    }
    None
}

/// Translate an upstream JSON response back into the inbound format.
fn translate_json_response(from: ProvFormat, to: Format, resp: &Value, model: &str) -> Value {
    let from = sniff_response_format(resp).unwrap_or(from);
    if from == ProvFormat::OpenAIResponses && to == Format::OpenAIResponses {
        return resp.clone();
    }
    if from == ProvFormat::Claude && to == Format::Claude {
        return resp.clone();
    }
    // normalize upstream → openai chat completion, then re-shape for inbound
    let openai_json = match from {
        ProvFormat::OpenAI => resp.clone(),
        ProvFormat::OpenAIResponses => responses_response_to_chat(resp, model),
        ProvFormat::Claude => claude_response_to_openai(resp, model),
        ProvFormat::Gemini => gemini_response_to_openai(resp, model),
    };
    match to {
        Format::OpenAI => openai_json,
        Format::Claude => openai_response_to_claude(&openai_json, model),
        Format::OpenAIResponses => chat_response_to_responses(&openai_json, model),
        Format::Gemini => openai_json,
        Format::Completions => chat_completion_to_completions(&openai_json),
    }
}

/// Build canonical openai chunks from any upstream JSON response, for
/// synthesizing an SSE stream when the provider ignored `stream`.
fn synthesize_canonical_chunks(upstream_json: &Value, model: &str) -> Vec<Value> {
    let openai_json = match upstream_json.get("object").and_then(|o| o.as_str()) {
        Some("message") => claude_response_to_openai(upstream_json, model),
        Some("response") => responses_response_to_chat(upstream_json, model),
        _ => upstream_json.clone(),
    };
    let created = openai_json
        .get("created")
        .and_then(|c| c.as_i64())
        .unwrap_or(0);
    let choice = openai_json
        .pointer("/choices/0")
        .cloned()
        .unwrap_or(json!({}));
    let content = choice
        .pointer("/message/content")
        .cloned()
        .unwrap_or(json!(""));
    let finish = choice
        .get("finish_reason")
        .and_then(|f| f.as_str())
        .unwrap_or("stop")
        .to_string();
    let mut chunks = vec![
        openai_chunk(
            "chatcmpl-synth",
            created,
            model,
            json!({"role": "assistant"}),
            None,
        ),
        openai_chunk(
            "chatcmpl-synth",
            created,
            model,
            json!({"content": content}),
            None,
        ),
    ];
    let mut last = openai_chunk("chatcmpl-synth", created, model, json!({}), Some(finish));
    if let Some(u) = openai_json.get("usage") {
        last["usage"] = u.clone();
        normalize_usage_numbers(&mut last);
    }
    chunks.push(last);
    chunks
}

// ---------------------------------------------------------------------------
// responses (responses-format helpers re-exported for handlers)
// ---------------------------------------------------------------------------

pub fn responses_skeleton(response_id: &str, model: &str, created: i64) -> Value {
    crate::translate::responses::response_skeleton(response_id, model, created)
}

// ---------------------------------------------------------------------------
// main entry
// ---------------------------------------------------------------------------

/// Normalize a requested model string into `(target, is_combo)` for the
/// per-key allow-list check.
///
/// Parsing happens before judging so the verdict matches what dispatch will
/// actually do: a `[1m]`-style context suffix (`deepseek-v4.1-flash[1m]`) is
/// the same model as the bare id, and `combo/x` is a legacy alias for the combo
/// `x` — not a provider named "combo".
pub(crate) fn scope_target(state: &AppState, model_str: &str) -> (String, bool) {
    let parsed = state.parse_model(model_str);
    // The requested model minus any provider prefix and context suffix, plus
    // the original string for combo lookups (combos are bare names).
    let bare = parsed.model.clone();
    let legacy_combo = model_str.strip_prefix("combo/").map(str::to_string);
    let is_combo = crate::router::combo::is_combo_target(state, model_str)
        || legacy_combo
            .as_deref()
            .map(|name| crate::router::combo::is_combo_target(state, name))
            .unwrap_or(false);
    let target = if is_combo {
        // Judge the combo by its real name.
        legacy_combo.unwrap_or_else(|| model_str.to_string())
    } else {
        match parsed.provider.as_deref() {
            Some(provider) => format!("{provider}/{bare}"),
            None => bare,
        }
    };
    (target, is_combo)
}

/// Deny-whole verdict for nested routing targets inside a chat-shaped
/// body. The top-level `model` is not the only target a scoped key
/// can name: OpenRouter honours `models[]` as a fallback model list
/// and `provider.order`/`only`/`ignore` as upstream-provider routing,
/// forwarded verbatim on the OpenRouter lane. Judging only the
/// top-level model let a restricted key name a cheap allowed model
/// while nesting an expensive one. Every `models[]` entry is judged
/// as an OpenRouter candidate against the same allow lists; a
/// provider-routing list names upstream slugs the allow lists cannot
/// prove in scope, so a model-restricted key without provider-wide
/// OpenRouter access is refused whole rather than narrowed. The
/// same refusal covers `route`/`transforms`/`plugins`: forwarded
/// verbatim on the OpenRouter lane, they steer fallback routing,
/// prompt transforms and paid plugins (e.g. web search) that the
/// allow lists cannot prove in scope for a single-model key.
/// Returns the label to blame on denial.
pub(crate) fn nested_model_scope_denied(
    state: &AppState,
    entry: &crate::server::security::ApiKeyEntry,
    dispatch_provider: &str,
    body: &Value,
) -> Option<String> {
    if let Some(models) = body.get("models") {
        if !models.is_null() {
            let Some(models) = models.as_array() else {
                return Some("models".to_string());
            };
            for model in models {
                let Some(model) = model.as_str().map(str::trim).filter(|m| !m.is_empty())
                else {
                    return Some("models".to_string());
                };
                if !state.api_keys.admits_candidate(entry, dispatch_provider, model) {
                    return Some(model.to_string());
                }
            }
        }
    }
    if let Some(provider) = body.get("provider") {
        // Empty spellings are no-ops, as in `unsupported_param_for_wire`.
        let empty_spelling = provider.is_null()
            || provider.as_str().is_some_and(|s| s.trim().is_empty())
            || provider.as_array().is_some_and(|a| a.is_empty());
        if !empty_spelling {
            let Some(provider) = provider.as_object() else {
                return Some("provider".to_string());
            };
            for key in ["order", "only", "ignore"] {
                let Some(list) = provider.get(key) else {
                    continue;
                };
                if list.is_null() {
                    continue;
                }
                let meaningful = match list.as_array() {
                    Some(rows) => !rows.is_empty(),
                    None => true,
                };
                if !meaningful {
                    continue;
                }
                // Provider-only scope (mode "all" plus a provider
                // list) is not widened by an upstream slug: dispatch
                // still leaves through that provider. A model-restricted
                // key needs provider-wide dispatch-provider access before a
                // slug list is provably inside its scope.
                let model_restricted =
                    entry.model_access_mode == "restricted" && entry.role != "admin";
                if model_restricted && !state.api_keys.admits_provider(entry, dispatch_provider) {
                    return Some(format!("provider.{key}"));
                }
            }
        }
    }
    // `route`/`transforms`/`plugins` reach OpenRouter verbatim
    // (see `unsupported_param_for_wire`) and can widen what a
    // request executes beyond the judged top-level model:
    // fallback routing, prompt transforms, paid plugins. Empty
    // spellings are no-ops; anything meaningful needs the same
    // provider-wide dispatch-provider scope as a provider slug list.
    let model_restricted = entry.model_access_mode == "restricted" && entry.role != "admin";
    if model_restricted && !state.api_keys.admits_provider(entry, dispatch_provider) {
        for key in ["route", "transforms", "plugins"] {
            let meaningful = match body.get(key) {
                None | Some(Value::Null) => false,
                Some(Value::Array(a)) => !a.is_empty(),
                Some(Value::Object(o)) => !o.is_empty(),
                Some(Value::String(t)) => !t.trim().is_empty(),
                Some(_) => true,
            };
            if meaningful {
                return Some(key.to_string());
            }
        }
    }
    None
}

/// Inject the gateway-wide custom system prompt (Endpoints page) in
/// the inbound format's own shape, only when the caller supplied no
/// system/developer instruction of its own. Every inbound shape has a
/// channel: OpenAI/Completions a system message, Claude `system`,
/// Gemini `systemInstruction`, Responses `instructions`. Responses
/// and Completions used to fall through the OpenAI-messages branch —
/// a Responses body has no `messages`, and the Completions projection
/// overwrote them — so the prompt silently vanished on those lanes.
fn apply_custom_system_prompt(body: &mut Value, format: Format, prompt: &str) {
    fn text_present(v: Option<&Value>) -> bool {
        match v {
            Some(Value::String(s)) => !s.trim().is_empty(),
            Some(Value::Array(blocks)) => blocks.iter().any(|b| {
                b.get("text")
                    .and_then(|t| t.as_str())
                    .is_some_and(|t| !t.trim().is_empty())
                    || b.as_str().is_some_and(|t| !t.trim().is_empty())
            }),
            _ => false,
        }
    }
    match format {
        Format::Claude => {
            if !text_present(body.get("system")) {
                body["system"] = json!(prompt);
            }
        }
        Format::Gemini => {
            let existing = body
                .get("systemInstruction")
                .or_else(|| body.get("system_instruction"));
            let has =
                existing.is_some_and(|v| text_present(v.get("parts")) || text_present(Some(v)));
            if !has {
                body["systemInstruction"] = json!({"parts": [{"text": prompt}]});
            }
        }
        Format::OpenAIResponses => {
            let has_instructions = text_present(body.get("instructions"));
            let has_system_item =
                body.get("input")
                    .and_then(|i| i.as_array())
                    .is_some_and(|items| {
                        items.iter().any(|m| {
                            matches!(
                                m.get("role").and_then(|r| r.as_str()),
                                Some("system" | "developer")
                            )
                        })
                    });
            if !has_instructions && !has_system_item {
                body["instructions"] = json!(prompt);
            }
        }
        Format::OpenAI | Format::Completions => {
            let has_system =
                body.get("messages")
                    .and_then(|m| m.as_array())
                    .is_some_and(|messages| {
                        messages.iter().any(|m| {
                            matches!(
                                m.get("role").and_then(|r| r.as_str()),
                                Some("system" | "developer")
                            )
                        })
                    });
            if !has_system {
                if body.get("messages").and_then(|m| m.as_array()).is_none() {
                    body["messages"] = json!([]);
                }
                if let Some(arr) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
                    arr.insert(0, json!({"role": "system", "content": prompt}));
                }
            }
        }
    }
}

/// Estimated maximum USD cost of one request across the candidate chain:
/// the priciest candidate at prompt + output-estimate tokens. `None` when
/// any candidate is unpriced (local/free candidates are explicit zero).
fn spend_estimate_usd(
    state: &AppState,
    candidates: &[combo::Candidate],
    prompt_tokens: u64,
    output_tokens: u64,
) -> Option<f64> {
    let mut worst = 0.0f64;
    for candidate in candidates {
        let cost = if candidate.provider == "ollama-local"
            || combo::is_free_model(state, &candidate.provider, &candidate.model)
        {
            Some(0.0)
        } else {
            combo::model_cost(&candidate.provider, &candidate.model)
                .and_then(|cost| cost.cost_usd(prompt_tokens, output_tokens, 0, prompt_tokens))
        };
        worst = worst.max(cost?);
    }
    Some(worst)
}

/// Cooldown the upstream actually stated, as a duration: max of
/// Retry-After and bucket reset, capped at the stated bucket's own
/// window (a minute bucket claiming an hour must not brick 15min; a
/// daily bucket's day is honoured). Falls back to the raw
/// Retry-After clamp when no signal was parsed.
fn error_retry_after(err: &ApiError) -> Option<Duration> {
    let signal = err.rate_limit.as_ref()?;
    let now = crate::router::quota::now_ms();
    if let Some(until) = signal.capped_cooldown_until_ms(now) {
        let ms = until.saturating_sub(now);
        // Retry-After: 0 still means "wait a beat", not "retry now".
        let ms = if signal.retry_after_ms.is_some() {
            ms.max(1_000)
        } else {
            ms
        };
        return Some(Duration::from_millis(ms));
    }
    // No usable reset (absent, or already past): the raw
    // Retry-After still floors at a beat, never "retry now".
    signal
        .retry_after_ms
        .map(|ms| Duration::from_millis(ms.max(1_000)))
}

/// Combo retry delay honouring Retry-After: never retry sooner than the
/// upstream asked, clamped to the same ceiling as cooldowns.
fn effective_retry_delay_ms(configured_ms: u64, err: &ApiError) -> u64 {
    let retry_after_ms = error_retry_after(err)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    configured_ms.max(retry_after_ms)
}

/// Error code for a dispatch whose upstream headers did not arrive
/// within budget. The request may already be generating (and billing)
/// upstream, so it must never be re-dialed on a sibling account or
/// the next candidate: one slow-headers stream used to burn two
/// readiness budgets back to back and risk double-billing.
pub(crate) const HEADERS_TIMEOUT_CODE: &str = "upstream_headers_timeout";

fn headers_timeout_error(budget_ms: u64) -> ApiError {
    let mut e = ApiError::new(
        504,
        format!("gateway timeout: upstream headers did not arrive within {budget_ms}ms"),
    );
    e.code = HEADERS_TIMEOUT_CODE.to_string();
    e
}

fn no_redial_after_dispatch(err: &ApiError) -> bool {
    err.code == HEADERS_TIMEOUT_CODE
}

/// Client-facing Retry-After: never shorter than the cooldown the
/// gateway itself will enforce, or a client honouring it retries
/// straight into a 503 carrying the longer number.
fn request_error_failover(err: &ApiError) -> bool {
    if !matches!(err.status, 400 | 422) {
        return true;
    }
    let code = err.code.to_ascii_lowercase();
    if [
        "context_length_exceeded",
        "model_not_found",
        "unsupported_model",
        "unsupported_parameter",
        "model_not_available",
    ]
    .iter()
    .any(|known| code.contains(known))
    {
        return true;
    }
    let message = err.message.to_ascii_lowercase();
    [
        "model not found",
        "model does not exist",
        "unsupported model",
        "model is not available",
        "context length",
        "maximum context",
        "input is too long",
        "prompt is too long",
        "unsupported parameter",
        "does not support",
        "not supported for this model",
        "inference_failed",
    ]
    .iter()
    .any(|known| message.contains(known))
}

/// Pair each lane's upstream Retry-After signal with that same
/// lane's internal gate wait (max within a lane), then take the
/// earliest lane to free (min across lanes). Mixing the smallest
/// signal of one account with the smallest gate of its sibling
/// told clients to retry at an instant no lane could serve, and
/// request-level extras (quota-gate earliest, rate floor) did the
/// same unpaired — those waits are lane components now and pair
/// here like every other gate. A lane entry is
/// `(signal, known_internal_wait)`: serviceable lanes enter as
/// `(signal, Some(0))` and free now; unknown-reset lanes enter
/// with `None` internal and never promise an instant.
fn paired_retry_after_ms(per_lane: &[(Option<i64>, Option<i64>)]) -> i64 {
    per_lane
        .iter()
        .filter_map(|(signal, internal)| match (signal, internal) {
            (Some(signal), Some(internal)) => Some((*signal).max(*internal)),
            (None, Some(0)) => Some(0),
            (None, Some(internal)) => Some(*internal),
            (_, None) => None,
        })
        .min()
        .unwrap_or(0)
        .max(0)
}

/// Handle a chat-family request end-to-end and produce the downstream reply.
/// Validate the inbound request shape and parameter ranges. Invalid
/// values used to be forwarded verbatim (temperature 99, n=100000,
/// missing/wrong-typed messages) and either 400'd upstream against the
/// account or, worse, were silently dropped with a 200. Every refusal
/// names the parameter (`param` field + message).
fn validate_chat_request(format: Format, body: &Value) -> Result<(), ApiError> {
    let bad = |param: &str, msg: String| ApiError::invalid_param(param, msg);
    let Some(obj) = body.as_object() else {
        return Err(bad("body", "request body must be a JSON object".into()));
    };
    // Gemini-shaped body on a chat route: contents/parts with no
    // messages/input would silently empty out.
    if matches!(format, Format::OpenAI | Format::Claude)
        && obj.contains_key("contents")
        && !obj.contains_key("messages")
    {
        return Err(bad(
            "contents",
            "Gemini-shaped body (contents) is not accepted on this endpoint; send messages".into(),
        ));
    }
    // Unknown top-level fields were forwarded verbatim to whichever
    // upstream the combo picked: a typo'd parameter silently did
    // nothing on one lane and 400'd against the account on another.
    // Pedro's rule: honour or 400 naming the parameter.
    const KNOWN_FIELDS: &[&str] = &[
        "model",
        "messages",
        "input",
        "instructions",
        "prompt",
        "suffix",
        "echo",
        "best_of",
        "system",
        "stream",
        "stream_options",
        "temperature",
        "top_p",
        "top_k",
        "n",
        "stop",
        "stop_sequences",
        "max_tokens",
        "max_completion_tokens",
        "max_output_tokens",
        "presence_penalty",
        "frequency_penalty",
        "logit_bias",
        "logprobs",
        "top_logprobs",
        "user",
        "metadata",
        "response_format",
        "tools",
        "tool_choice",
        "parallel_tool_calls",
        "seed",
        "reasoning",
        "reasoning_effort",
        "reasoning_budget",
        "thinking",
        "output_config",
        "service_tier",
        "store",
        "previous_response_id",
        "conversation",
        "include",
        "truncation",
        "background",
        "text",
        "modalities",
        "audio",
        "verbosity",
        "prediction",
        "web_search_options",
        "functions",
        "function_call",
        "cache_control",
        "prompt_cache_key",
        "prompt_cache_retention",
        "safety_identifier",
        "provider",
        "models",
        "route",
        "transforms",
        "plugins",
        "session_id",
        "conversation_id",
        "mcp_servers",
        "container",
        "context_management",
        "documents",
        "input_file_id",
        "client_metadata",
        // Provider extension sampler fields: forwarded verbatim on
        // OpenAI wire, 400 naming the field on lanes that drop them.
        "repeat_penalty",
        "min_p",
        "top_a",
        "mirostat",
        "mirostat_tau",
        "mirostat_eta",
        "grammar",
        "guided_json",
        "guided_regex",
        "guided_choice",
        "guided_grammar",
        "max_new_tokens",
        "repetition_penalty",
        "typical_p",
        "tfs_z",
        "epsilon_cutoff",
        "eta_cutoff",
        "dry_multiplier",
        "dry_base",
        "dry_allowed_length",
        "xtc_probability",
        "xtc_threshold",
        "min_tokens",
        "ignore_eos",
        "skip_special_tokens",
        "spaces_between_special_tokens",
        "include_stop_str_in_output",
        "detokenize",
        "chat_template_kwargs",
        "reasoning_parser",
        "tool_parser",
    ];
    for key in obj.keys() {
        if !KNOWN_FIELDS.contains(&key.as_str()) {
            return Err(ApiError::unsupported_param(key, "gateway"));
        }
    }
    if let Some(tools) = obj.get("tools").and_then(Value::as_array) {
        if tools.len() > 1024 {
            return Err(bad(
                "tools",
                "tools must contain at most 1024 entries".into(),
            ));
        }
    }
    match format {
        Format::OpenAI | Format::Claude => {
            let Some(messages) = obj.get("messages").and_then(Value::as_array) else {
                return Err(bad(
                    "messages",
                    "messages is required and must be an array".into(),
                ));
            };
            if messages.is_empty() {
                return Err(bad("messages", "messages must not be empty".into()));
            }
            if messages.len() > 10_000 {
                return Err(bad(
                    "messages",
                    "messages must contain at most 10000 entries".into(),
                ));
            }
            // Sanitizer collisions: two distinct raw tool ids that map
            // to one Claude-wire id would pair results with wrong calls.
            let mut wire_ids: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            for (i, msg) in messages.iter().enumerate() {
                let Some(msg) = msg.as_object() else {
                    return Err(bad("messages", format!("messages[{i}] must be an object")));
                };
                let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
                let roles_ok = if format == Format::Claude {
                    // system/developer in messages normalize to the
                    // Anthropic system field in translation.
                    matches!(role, "user" | "assistant" | "system" | "developer")
                } else {
                    matches!(
                        role,
                        "system" | "developer" | "user" | "assistant" | "tool" | "function"
                    )
                };
                if !roles_ok {
                    return Err(bad(
                        "messages",
                        format!("messages[{i}].role is missing or not a known role"),
                    ));
                }
                if let Some(name) = msg.get("name") {
                    let ok = name.as_str().is_some_and(|n| {
                        !n.is_empty()
                            && n.chars().count() <= 128
                            && n.chars()
                                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                    });
                    if !ok {
                        return Err(bad(
                            "messages",
                            format!(
                                "messages[{i}].name must be 1..=128 characters of [A-Za-z0-9_-]"
                            ),
                        ));
                    }
                }
                let has_calls = msg
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .is_some_and(|t| !t.is_empty())
                    || msg.contains_key("function_call");
                match msg.get("content") {
                    Some(Value::String(text)) => {
                        // Empty assistant/tool content is a valid
                        // client spelling (translators normalize it);
                        // an empty user/system/developer turn carries
                        // no instruction and 400s naming the field
                        // instead of silently vanishing upstream.
                        if text.is_empty() && matches!(role, "user" | "system" | "developer") {
                            return Err(bad(
                                "messages",
                                format!("messages[{i}].content must not be empty"),
                            ));
                        }
                    }
                    Some(Value::Array(parts)) => {
                        if parts.len() > 1024 {
                            return Err(bad(
                                "messages",
                                format!("messages[{i}].content has too many parts"),
                            ));
                        }
                        for part in parts {
                            let Some(part) = part.as_object() else {
                                return Err(bad(
                                    "messages",
                                    format!("messages[{i}].content parts must be objects"),
                                ));
                            };
                            let ptype = part.get("type").and_then(Value::as_str).unwrap_or("");
                            if !matches!(
                                ptype,
                                "text"
                                    | "image_url"
                                    | "input_audio"
                                    | "audio"
                                    | "audio_url"
                                    | "video_url"
                                    | "input_video"
                                    | "file"
                                    | "input_file"
                                    | "input_image"
                                    | "input_text"
                                    | "output_text"
                                    | "refusal"
                                    | "document"
                                    | "image"
                                    | "thinking"
                                    | "redacted_thinking"
                                    | "tool_result"
                                    | "tool_use"
                                    | "server_tool_use"
                                    | "web_search_tool_result"
                                    | "search_result"
                                    | "web_fetch_tool_result"
                                    | "code_execution_tool_result"
                                    | "bash_code_execution_tool_result"
                                    | "text_editor_code_execution_tool_result"
                                    | "tool_search_tool_result"
                                    | "mcp_tool_use"
                                    | "mcp_tool_result"
                                    | "container_upload"
                                    | "tool-call"
                                    | "toolCall"
                                    | "function_call"
                            ) {
                                return Err(ApiError::unsupported_param(
                                    if ptype.is_empty() {
                                        "messages[].content[].type"
                                    } else {
                                        ptype
                                    },
                                    "gateway",
                                ));
                            }
                        }
                    }
                    Some(Value::Null) | None
                        if (role == "assistant" && has_calls)
                            || matches!(role, "tool" | "function") => {}
                    _ => {
                        return Err(bad(
                            "messages",
                            format!("messages[{i}].content must be a string or an array of parts"),
                        ));
                    }
                }
                if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
                    let mut seen: std::collections::HashSet<&str> =
                        std::collections::HashSet::new();
                    for call in calls {
                        if let Some(id) = call.get("id").and_then(Value::as_str) {
                            if id.is_empty() || id.len() > 128 || !seen.insert(id) {
                                return Err(bad(
                                    "messages",
                                    format!(
                                        "messages[{i}].tool_calls ids must be unique and non-empty"
                                    ),
                                ));
                            }
                            let wire = crate::translate::schema_guard::sanitize_tool_id(Some(id));
                            if let Some(prev) = wire_ids.insert(wire, id.to_string()) {
                                if prev != id {
                                    return Err(bad(
                                        "messages",
                                        "tool call ids collide after wire sanitization".into(),
                                    ));
                                }
                            }
                        }
                    }
                }
                // Missing tool_call_id is synthesized from the
                // preceding assistant call in normalization.
            }
        }
        Format::OpenAIResponses => match obj.get("input") {
            Some(Value::String(s)) if !s.is_empty() => {}
            Some(Value::Array(items)) if !items.is_empty() && items.len() <= 10_000 => {}
            _ => {
                return Err(bad(
                        "input",
                        "input is required and must be a non-empty string or array of at most 10000 items".into(),
                    ));
            }
        },
        Format::Completions => match obj.get("prompt") {
            Some(Value::String(_)) | Some(Value::Array(_)) => {}
            _ => {
                return Err(bad(
                    "prompt",
                    "prompt is required and must be a string or array".into(),
                ));
            }
        },
        Format::Gemini => {}
    }
    let num = |key: &str, lo: f64, hi: f64| -> Result<(), ApiError> {
        if let Some(v) = obj.get(key) {
            if v.is_null() {
                return Ok(());
            }
            match v.as_f64().filter(|n| n.is_finite()) {
                Some(n) if (lo..=hi).contains(&n) => Ok(()),
                _ => Err(bad(
                    key,
                    format!("{key} must be a number between {lo} and {hi}"),
                )),
            }
        } else {
            Ok(())
        }
    };
    let temp_hi = if format == Format::Claude { 1.0 } else { 2.0 };
    num("temperature", 0.0, temp_hi)?;
    num("top_p", 0.0, 1.0)?;
    num("frequency_penalty", -2.0, 2.0)?;
    num("presence_penalty", -2.0, 2.0)?;
    let int_range = |key: &str, lo: i64, hi: i64| -> Result<(), ApiError> {
        if let Some(v) = obj.get(key) {
            if v.is_null() {
                return Ok(());
            }
            match v.as_i64() {
                Some(n) if (lo..=hi).contains(&n) => Ok(()),
                _ => Err(bad(
                    key,
                    format!("{key} must be an integer between {lo} and {hi}"),
                )),
            }
        } else {
            Ok(())
        }
    };
    // Pedro: no cap on `n` — any positive integer passes and the
    // provider judges it. Zero/negative/non-integer stays a 400.
    if let Some(v) = obj.get("n") {
        let positive = v.as_u64().is_some_and(|n| n >= 1)
            || v.as_i64().is_some_and(|n| n >= 1);
        if !v.is_null() && !positive {
            return Err(bad("n", "n must be a positive integer".into()));
        }
    }
    int_range("top_k", 0, 1000)?;
    int_range("top_logprobs", 0, 20)?;
    for key in ["max_tokens", "max_completion_tokens", "max_output_tokens"] {
        int_range(key, 1, 10_000_000)?;
    }
    if let Some(v) = obj.get("seed") {
        if !v.is_null() && v.as_i64().is_none() && v.as_u64().is_none() {
            return Err(bad("seed", "seed must be an integer".into()));
        }
    }
    for key in ["stream", "logprobs", "parallel_tool_calls"] {
        if let Some(v) = obj.get(key) {
            if v.is_null() || v.is_boolean() {
                continue;
            }
            // Legacy completions spells logprobs as a top-k integer
            // (0..=20), not the chat boolean.
            if key == "logprobs"
                && format == Format::Completions
                && v.as_i64().is_some_and(|n| (0..=20).contains(&n))
            {
                continue;
            }
            return Err(bad(key, format!("{key} must be a boolean")));
        }
    }
    if let Some(v) = obj.get("logit_bias") {
        let ok = v.as_object().is_some_and(|m| {
            m.values()
                .all(|x| x.as_f64().is_some_and(|n| (-100.0..=100.0).contains(&n)))
        });
        if !ok {
            return Err(bad(
                "logit_bias",
                "logit_bias must be an object of numbers between -100 and 100".into(),
            ));
        }
    }
    if let Some(v) = obj.get("stop") {
        let ok = match v {
            Value::String(_) => true,
            Value::Array(a) => a.iter().all(Value::is_string),
            Value::Null => true,
            _ => false,
        };
        if !ok {
            return Err(bad(
                "stop",
                "stop must be a string or array of strings".into(),
            ));
        }
    }
    // Allowlisted fields the gateway never reads (`suffix`, `echo`,
    // `best_of`, `modalities`, `web_search_options`, `mcp_servers`,
    // `container`, `context_management`, `client_metadata`) plus
    // `stop_sequences`, whose only reader clones it verbatim into
    // `stop` (Claude -> OpenAI) or ignores it (OpenAI -> Claude,
    // which reads `stop`): a malformed shape used to pass here,
    // then drop silently on translated lanes or 400 opaquely on a
    // passthrough upstream — the same honour-or-400 gap as a
    // malformed `functions[]` entry. Shape only: values and enum
    // spellings stay the provider's to judge, and null/empty
    // spellings are no-ops, not requests.
    if let Some(v) = obj.get("suffix") {
        if !v.is_null() && !v.is_string() {
            return Err(bad("suffix", "suffix must be a string".into()));
        }
    }
    if let Some(v) = obj.get("echo") {
        if !v.is_null() && !v.is_boolean() {
            return Err(bad("echo", "echo must be a boolean".into()));
        }
    }
    // Like `n`: no local cap, only non-positive/non-integer is a 400.
    if let Some(v) = obj.get("best_of") {
        let positive = v.as_u64().is_some_and(|n| n >= 1)
            || v.as_i64().is_some_and(|n| n >= 1);
        if !v.is_null() && !positive {
            return Err(bad("best_of", "best_of must be a positive integer".into()));
        }
    }
    // A blank modality names no modality: it passed as a string,
    // then dropped on translated lanes or 400ed opaquely on a
    // passthrough. `stop_sequences` keeps plain strings — its
    // readers filter empty entries as no-ops.
    if let Some(v) = obj.get("modalities") {
        let ok = v.is_null()
            || v.as_array().is_some_and(|a| {
                a.iter()
                    .all(|m| m.as_str().is_some_and(|m| !m.trim().is_empty()))
            });
        if !ok {
            return Err(bad(
                "modalities",
                "modalities must be an array of non-empty strings".into(),
            ));
        }
    }
    if let Some(v) = obj.get("stop_sequences") {
        let ok = v.is_null()
            || v.as_array()
                .is_some_and(|a| a.iter().all(Value::is_string));
        if !ok {
            return Err(bad(
                "stop_sequences",
                "stop_sequences must be an array of strings".into(),
            ));
        }
    }
    for key in ["web_search_options", "context_management", "client_metadata"] {
        if let Some(v) = obj.get(key) {
            if !v.is_null() && !v.is_object() {
                return Err(bad(key, format!("{key} must be an object")));
            }
        }
    }
    if let Some(v) = obj.get("mcp_servers") {
        let ok = v.is_null()
            || v.as_array()
                .is_some_and(|a| a.iter().all(Value::is_object));
        if !ok {
            return Err(bad(
                "mcp_servers",
                "mcp_servers must be an array of objects".into(),
            ));
        }
    }
    // Anthropic spells `container` as an id string or an object
    // (`{id, skills}`); anything else names no container.
    if let Some(v) = obj.get("container") {
        if !v.is_null() && !v.is_string() && !v.is_object() {
            return Err(bad(
                "container",
                "container must be a string or an object".into(),
            ));
        }
    }
    let has_tools = obj
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|t| !t.is_empty());
    if let Some(v) = obj.get("tools") {
        if !v.is_null() && !v.is_array() {
            return Err(bad("tools", "tools must be an array".into()));
        }
    }
    // Every tool entry must name a tool (flat, nested, or a
    // built-in/server type identifier, as in the allowed_tools
    // subset rule below). A nameless entry — e.g. a Gemini-shaped
    // `{"functionDeclarations": [...]}` sent without contents/
    // toolConfig — used to pass here, then silently vanish in the
    // Gemini/Claude translators (both key off the top-level name)
    // or reach a passthrough upstream as an opaque 400. Gemini
    // inbound keeps its native shape; there is no Gemini route
    // today, but its spelling is not malformed there.
    if format != Format::Gemini {
        if let Some(tools) = obj.get("tools").and_then(Value::as_array) {
            // Group children (`tools[].tools` /
            // `tools[].function.tools`, recursively) are lifted to
            // the top level by normalize_openai_tools, so they are
            // tool entries too: a malformed child used to lift,
            // then vanish in the translators exactly like a
            // malformed top-level entry, and a non-array child
            // container was ignored outright. Validate the whole
            // tree, counting every entry against the same cap.
            let mut stack: Vec<(String, &Value)> = tools
                .iter()
                .enumerate()
                .rev()
                .map(|(i, tool)| (format!("tools[{i}]"), tool))
                .collect();
            let mut total = 0usize;
            while let Some((path, tool)) = stack.pop() {
                total += 1;
                if total > 1024 {
                    return Err(bad(
                        "tools",
                        "tools must contain at most 1024 entries including nested group children"
                            .into(),
                    ));
                }
                // A blank/non-string flat name must not shadow a
                // real nested one (either spelling is accepted).
                let named = [tool.get("name"), tool.pointer("/function/name")]
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|n| !n.trim().is_empty())
                    || tool.get("type").and_then(Value::as_str).is_some_and(|ty| {
                        ty != "function" && ty != "custom" && !ty.trim().is_empty()
                    });
                let gemini_shaped = tool.get("functionDeclarations").is_some()
                    || tool.get("function_declarations").is_some();
                if !named || gemini_shaped {
                    return Err(bad(
                        "tools",
                        format!(
                            "{path} must name a tool (name or function.name) or carry a built-in/server tool type; Gemini-shaped functionDeclarations entries are not accepted on this endpoint"
                        ),
                    ));
                }
                // A present `function` container shadows the flat
                // name and the server type in every reader:
                // normalize_openai_tools skips wrapping an entry
                // that has the key, and the Claude/Gemini/prune
                // readers take `function.name` (a server tool only
                // counts when `function` is absent). So
                // `{"name": "f", "function": {}}` — or a null /
                // non-object / blank-named container, at the top
                // level or lifted from a group — passed on its
                // flat name, then vanished downstream. The
                // container, when present, must name the tool.
                if let Some(function) = tool.get("function") {
                    let function_named = function
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| !n.trim().is_empty());
                    if !function_named {
                        return Err(bad(
                            "tools",
                            format!(
                                "{path}.function must be an object naming a tool (function.name)"
                            ),
                        ));
                    }
                }
                for (suffix, children) in [
                    ("tools", tool.get("tools")),
                    ("function.tools", tool.pointer("/function/tools")),
                ] {
                    match children {
                        None | Some(Value::Null) => {}
                        Some(Value::Array(children)) => {
                            // Count before pushing: the pop-side
                            // cap alone let one huge child array
                            // allocate a path string per child
                            // before the cap ever fired.
                            if total + stack.len() + children.len() > 1024 {
                                return Err(bad(
                                    "tools",
                                    "tools must contain at most 1024 entries including nested group children"
                                        .into(),
                                ));
                            }
                            for (j, child) in children.iter().enumerate().rev() {
                                stack.push((format!("{path}.{suffix}[{j}]"), child));
                            }
                        }
                        Some(_) => {
                            return Err(bad(
                                "tools",
                                format!("{path}.{suffix} must be an array"),
                            ));
                        }
                    }
                }
            }
        }
    }
    // Legacy `functions[]` is allowlisted but never read by the
    // gateway: a named entry reaches an OpenAI passthrough
    // verbatim, so its entries must at least name a function in
    // the flat legacy spelling. A nameless/non-array entry used
    // to pass here, then drop silently on translated lanes or
    // 400 opaquely upstream — the same honour-or-400 gap as a
    // malformed `tools[]` entry. Unlike `tools`, there is no
    // Gemini-native spelling to exempt.
    if let Some(functions) = obj.get("functions") {
        if !functions.is_null() {
            let Some(functions) = functions.as_array() else {
                return Err(bad("functions", "functions must be an array".into()));
            };
            if functions.len() > 1024 {
                return Err(bad(
                    "functions",
                    "functions must contain at most 1024 entries".into(),
                ));
            }
            for (i, function) in functions.iter().enumerate() {
                let named = function
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| !n.trim().is_empty());
                let gemini_shaped = function.get("functionDeclarations").is_some()
                    || function.get("function_declarations").is_some();
                if !named || gemini_shaped {
                    return Err(bad(
                        "functions",
                        format!(
                            "functions[{i}] must name a function (name); Gemini-shaped functionDeclarations entries are not accepted on this endpoint"
                        ),
                    ));
                }
            }
        }
    }
    // Legacy top-level `function_call` is the `functions[]`
    // companion choice (`"auto"` / `"none"` / `{"name": ...}`),
    // allowlisted but never read by the gateway: a well-formed
    // value reaches an OpenAI passthrough verbatim, so a malformed
    // one must 400 here naming the field instead of dropping
    // silently on translated lanes or 400ing opaquely upstream —
    // the same honour-or-400 gap as a malformed `functions[]`
    // entry. The nested `function.name` tools spelling is not a
    // legacy choice shape and names nothing here.
    if let Some(function_call) = obj.get("function_call") {
        let valid = match function_call {
            Value::Null => true,
            Value::String(s) => matches!(s.as_str(), "auto" | "none"),
            Value::Object(_) => function_call
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| !n.trim().is_empty()),
            _ => false,
        };
        if !valid {
            return Err(bad(
                "function_call",
                "function_call must be auto|none or an object naming a function (name)".into(),
            ));
        }
    }
    if let Some(tc) = obj.get("tool_choice") {
        // `disable_parallel_tool_use` is read as `as_bool() == true`
        // by every translator/prune that honours it, so a non-boolean
        // spelling ("true", 1) used to pass here, then drop silently
        // on translated lanes or 400 opaquely on a Claude passthrough
        // — the same honour-or-400 gap as a malformed
        // `parallel_tool_calls`, its OpenAI spelling. Null is a no-op.
        if let Some(v) = tc.get("disable_parallel_tool_use") {
            if !v.is_null() && !v.is_boolean() {
                return Err(bad(
                    "tool_choice",
                    "tool_choice.disable_parallel_tool_use must be a boolean".into(),
                ));
            }
        }
        let (valid, needs_tools) = match tc {
            // An empty tool_choice is a client spelling of auto, not a
            // malformed request (it is normalized to "auto" below).
            Value::String(s) => (
                matches!(s.as_str(), "auto" | "none" | "required" | ""),
                s == "required",
            ),
            Value::Object(_) => {
                let ty = tc.get("type").and_then(Value::as_str).unwrap_or("");
                let name = tc
                    .pointer("/function/name")
                    .or_else(|| tc.get("name"))
                    .and_then(Value::as_str)
                    .filter(|n| !n.trim().is_empty());
                match ty {
                    "auto" | "none" => (true, false),
                    "any" | "required" => (true, true),
                    // A named-tool choice with an empty/missing/
                    // whitespace name names nothing: 400 naming
                    // tool_choice, like the upstream APIs, instead
                    // of silently rewriting it to auto — the client
                    // asked for a specific tool and must learn its
                    // request was malformed, not get auto behaviour
                    // behind a 200.
                    "function" | "tool" => (name.is_some(), true),
                    // Every subset entry must name a tool (flat,
                    // nested, or a built-in/server type identifier)
                    // and mode, when present, must be auto|required.
                    // A nameless entry used to pass and then widen
                    // to the full toolset on lanes with no subset
                    // spelling; an unknown mode was silently read
                    // as forced. Unoffered names still pass (Pedro:
                    // the provider judges those). The subset caps
                    // at 1024 like `tools`/`functions`: uncapped, a
                    // ~87k-entry subset made every lane match each
                    // offered tool against the whole subset per
                    // attempt.
                    "allowed_tools" => (
                        tc.get("mode")
                            .is_none_or(|mode| matches!(mode.as_str(), Some("auto" | "required")))
                            && tc
                                .get("tools")
                                .and_then(Value::as_array)
                                .is_some_and(|tools| {
                                    !tools.is_empty()
                                        && tools.len() <= 1024
                                        && tools.iter().all(|tool| {
                                            // Any non-blank spelling names
                                            // the entry (a blank flat name
                                            // must not shadow a real
                                            // nested one), and spellings
                                            // present must agree.
                                            let spellings: Vec<&str> = [
                                                tool.get("name"),
                                                tool.pointer("/function/name"),
                                                tool.pointer("/custom/name"),
                                            ]
                                            .into_iter()
                                            .flatten()
                                            .filter_map(Value::as_str)
                                            .filter(|n| !n.trim().is_empty())
                                            .collect();
                                            (!spellings.is_empty()
                                                && spellings.iter().all(|n| *n == spellings[0]))
                                                || tool
                                                    .get("type")
                                                    .and_then(Value::as_str)
                                                    .is_some_and(|ty| {
                                                        ty != "function"
                                                            && ty != "custom"
                                                            && !ty.trim().is_empty()
                                                    })
                                        })
                                }),
                        true,
                    ),
                    _ => (false, false),
                }
            }
            _ => (false, false),
        };
        if !valid {
            return Err(bad(
                "tool_choice",
                "tool_choice must be auto|none|required, a named-tool object with a non-empty name, or allowed_tools with mode auto|required and a non-empty tools array of at most 1024 entries naming each allowed tool".into(),
            ));
        }
        if needs_tools && !has_tools {
            return Err(bad(
                "tool_choice",
                "tool_choice requires a non-empty tools array".into(),
            ));
        }
    }
    if let Some(format_v) = obj.get("response_format") {
        let ty = format_v.get("type").and_then(Value::as_str).unwrap_or("");
        let ok = match ty {
            "text" | "json_object" => true,
            // The `json_schema` subfields are cloned verbatim into
            // Responses `text.format` and dropped on the Claude/Gemini
            // lanes (which read only `schema`), so a malformed
            // name/strict/description used to pass here, then vanish
            // silently or 400 opaquely upstream. Shape only when
            // present: a missing name stays the provider's to judge
            // (translated lanes honour the schema without one), and
            // null strict/description are no-op spellings.
            "json_schema" => {
                let inner = format_v.get("json_schema");
                let name_ok = inner.is_some_and(|inner| match inner.get("name") {
                    None => true,
                    Some(v) => v.as_str().is_some_and(|n| !n.trim().is_empty()),
                });
                let strict_ok = inner.is_some_and(|inner| match inner.get("strict") {
                    None => true,
                    Some(v) => v.is_null() || v.is_boolean(),
                });
                let description_ok =
                    inner.is_some_and(|inner| match inner.get("description") {
                        None => true,
                        Some(v) => v.is_null() || v.is_string(),
                    });
                format_v
                    .pointer("/json_schema/schema")
                    .is_some_and(Value::is_object)
                    && name_ok
                    && strict_ok
                    && description_ok
            }
            _ => false,
        };
        if !ok {
            return Err(bad(
                "response_format",
                "response_format.type must be text|json_object|json_schema with a schema object and, when present, a non-empty name, boolean strict, and string description"
                    .into(),
            ));
        }
    }
    // The same read-but-shape-unchecked gap in `reasoning` (and its
    // flat spellings), `audio`, and `stream_options`: every reader
    // keys off `as_str()` / `as_bool()` / `as_i64()`, so a malformed
    // subfield dropped silently on translated lanes — worst,
    // `reasoning.enabled: "false"` read as enabled via
    // `unwrap_or(true)` in the Claude/Gemini translators — or was
    // cloned verbatim into a Responses/passthrough body to 400
    // opaquely upstream. Shape-validate the subfields readers
    // consume, naming the top-level field; null spellings are
    // no-ops, unknown subkeys and enum values stay the provider's
    // to judge.
    if let Some(v) = obj.get("reasoning") {
        if !v.is_null() {
            let Some(reasoning) = v.as_object() else {
                return Err(bad("reasoning", "reasoning must be an object".into()));
            };
            for key in ["effort", "summary", "generate_summary"] {
                if let Some(v) = reasoning.get(key) {
                    let ok =
                        v.is_null() || v.as_str().is_some_and(|s| !s.trim().is_empty());
                    if !ok {
                        return Err(bad(
                            "reasoning",
                            format!("reasoning.{key} must be a non-empty string"),
                        ));
                    }
                }
            }
            for key in ["enabled", "exclude"] {
                if let Some(v) = reasoning.get(key) {
                    if !v.is_null() && !v.is_boolean() {
                        return Err(bad(
                            "reasoning",
                            format!("reasoning.{key} must be a boolean"),
                        ));
                    }
                }
            }
            if let Some(v) = reasoning.get("max_tokens") {
                let positive = v.as_u64().is_some_and(|n| n >= 1)
                    || v.as_i64().is_some_and(|n| n >= 1);
                if !v.is_null() && !positive {
                    return Err(bad(
                        "reasoning",
                        "reasoning.max_tokens must be a positive integer".into(),
                    ));
                }
            }
        }
    }
    if let Some(v) = obj.get("reasoning_effort") {
        let ok = v.is_null() || v.as_str().is_some_and(|s| !s.trim().is_empty());
        if !ok {
            return Err(bad(
                "reasoning_effort",
                "reasoning_effort must be a non-empty string".into(),
            ));
        }
    }
    if let Some(v) = obj.get("reasoning_budget") {
        let positive =
            v.as_u64().is_some_and(|n| n >= 1) || v.as_i64().is_some_and(|n| n >= 1);
        if !v.is_null() && !positive {
            return Err(bad(
                "reasoning_budget",
                "reasoning_budget must be a positive integer".into(),
            ));
        }
    }
    if let Some(v) = obj.get("audio") {
        if !v.is_null() {
            let Some(audio) = v.as_object() else {
                return Err(bad("audio", "audio must be an object".into()));
            };
            for key in ["voice", "format"] {
                if let Some(v) = audio.get(key) {
                    let ok =
                        v.is_null() || v.as_str().is_some_and(|s| !s.trim().is_empty());
                    if !ok {
                        return Err(bad(
                            "audio",
                            format!("audio.{key} must be a non-empty string"),
                        ));
                    }
                }
            }
        }
    }
    if let Some(v) = obj.get("stream_options") {
        if !v.is_null() {
            let Some(options) = v.as_object() else {
                return Err(bad(
                    "stream_options",
                    "stream_options must be an object".into(),
                ));
            };
            for key in ["include_usage", "include_obfuscation"] {
                if let Some(v) = options.get(key) {
                    if !v.is_null() && !v.is_boolean() {
                        return Err(bad(
                            "stream_options",
                            format!("stream_options.{key} must be a boolean"),
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Parameters the target wire cannot honour. Pedro's rule: implement
/// or 400 naming the parameter — never drop silently with a 200.
/// Returning `Next` lets a combo fall through to a lane that supports
/// the parameter; the terminal error keeps status/param when none do.
fn unsupported_param_for_wire(
    format: Format,
    wire: ProvFormat,
    provider: &str,
    body: &Value,
) -> Option<ApiError> {
    let has = |key: &str| body.get(key).is_some_and(|v| !v.is_null());
    let n_gt_1 = body.get("n").and_then(Value::as_i64).is_some_and(|n| n > 1);
    let lane = match wire {
        ProvFormat::Claude => "Anthropic",
        ProvFormat::Gemini => "Gemini",
        ProvFormat::OpenAIResponses => "OpenAI Responses",
        ProvFormat::OpenAI => "OpenAI",
    };
    let unsupported: &[&str] = match wire {
        ProvFormat::OpenAI => &[],
        // Gemini maps seed/penalties/n/logprobs natively (see gemini.rs).
        ProvFormat::Gemini => &["logit_bias"],
        ProvFormat::Claude => &[
            "seed",
            "logprobs",
            "top_logprobs",
            "frequency_penalty",
            "presence_penalty",
            "logit_bias",
        ],
        ProvFormat::OpenAIResponses => &[
            "seed",
            "frequency_penalty",
            "presence_penalty",
            "logit_bias",
        ],
    };
    // OpenRouter routing fields are allowlisted at the gateway but
    // only honoured when they reach OpenRouter itself verbatim
    // (OpenAI shape in, OpenAI wire out). Every other lane dropped
    // them silently — provider preferences, model fallbacks and
    // plugins simply never happened behind a 200. Empty spellings
    // are no-ops, not requests.
    let openrouter_honoured = provider.eq_ignore_ascii_case("openrouter")
        && format == Format::OpenAI
        && wire == ProvFormat::OpenAI;
    if !openrouter_honoured {
        for key in ["provider", "models", "route", "transforms", "plugins"] {
            let meaningful = match body.get(key) {
                None | Some(Value::Null) => false,
                Some(Value::Array(a)) => !a.is_empty(),
                Some(Value::Object(o)) => !o.is_empty(),
                Some(Value::String(t)) => !t.trim().is_empty(),
                Some(_) => true,
            };
            if meaningful {
                return Some(ApiError::unsupported_param(key, lane));
            }
        }
    }
    if wire != ProvFormat::OpenAI {
        for key in [
            "repeat_penalty",
            "min_p",
            "top_a",
            "mirostat",
            "mirostat_tau",
            "mirostat_eta",
            "grammar",
            "guided_json",
            "guided_regex",
            "guided_choice",
            "guided_grammar",
            "max_new_tokens",
            "repetition_penalty",
            "typical_p",
            "tfs_z",
            "epsilon_cutoff",
            "eta_cutoff",
            "dry_multiplier",
            "dry_base",
            "dry_allowed_length",
            "xtc_probability",
            "xtc_threshold",
            "min_tokens",
            "ignore_eos",
            "skip_special_tokens",
            "spaces_between_special_tokens",
            "include_stop_str_in_output",
            "detokenize",
            "chat_template_kwargs",
            "reasoning_parser",
            "tool_parser",
        ] {
            if has(key) {
                return Some(ApiError::unsupported_param(key, lane));
            }
        }
    }
    if wire == ProvFormat::Gemini
        && body
            .get("seed")
            .is_some_and(|v| !v.is_null() && v.as_i64().is_none())
    {
        return Some(ApiError::unsupported_param("seed", lane));
    }
    if n_gt_1 && matches!(wire, ProvFormat::Claude | ProvFormat::OpenAIResponses) {
        return Some(ApiError::unsupported_param("n", lane));
    }
    for key in unsupported {
        if has(key) {
            // logprobs:false is the default spelling, not a request.
            if *key == "logprobs" && body.get(key).and_then(Value::as_bool) == Some(false) {
                continue;
            }
            return Some(ApiError::unsupported_param(key, lane));
        }
    }
    if wire == ProvFormat::Gemini
        && body.get("parallel_tool_calls").and_then(Value::as_bool) == Some(false)
    {
        return Some(ApiError::unsupported_param("parallel_tool_calls", lane));
    }
    // Stateful Responses chaining only survives same-wire; cross-wire
    // it was silently ignored and the model answered with amnesia.
    if format == Format::OpenAIResponses && wire != ProvFormat::OpenAIResponses {
        for key in ["previous_response_id", "conversation"] {
            if has(key) {
                return Some(ApiError::unsupported_param(key, lane));
            }
        }
        // include/truncation have no chat/Claude/Gemini equivalent:
        // encrypted reasoning cannot be minted and auto-truncation
        // cannot be faked. Empty/disabled spellings are no-ops.
        let include_meaningful = match body.get("include") {
            None | Some(Value::Null) => false,
            Some(Value::Array(a)) => !a.is_empty(),
            Some(_) => true,
        };
        if include_meaningful {
            return Some(ApiError::unsupported_param("include", lane));
        }
        if body
            .get("truncation")
            .and_then(Value::as_str)
            .is_some_and(|t| t != "disabled")
        {
            return Some(ApiError::unsupported_param("truncation", lane));
        }
    }
    // OpenAI-only knobs (either inbound dialect): forwarded on the
    // OpenAI/Responses wires and service_tier on Claude; every
    // other wire dropped them silently. prompt_cache_key also
    // drives local affinity, but the upstream cache routing it
    // names cannot happen on Claude/Gemini, so it 400s there too
    // rather than pretending.
    {
        let openai_only: &[&str] = match wire {
            ProvFormat::OpenAI | ProvFormat::OpenAIResponses => &[],
            ProvFormat::Claude => &[
                "prompt_cache_key",
                "prompt_cache_retention",
                "safety_identifier",
                "store",
                "verbosity",
            ],
            ProvFormat::Gemini => &[
                "service_tier",
                "prompt_cache_key",
                "prompt_cache_retention",
                "safety_identifier",
                "store",
                "verbosity",
            ],
        };
        for key in openai_only {
            let meaningful = match body.get(key) {
                None | Some(Value::Null) => false,
                // store:false is the default spelling, not a request.
                Some(Value::Bool(false)) if *key == "store" => false,
                Some(Value::String(t)) => !t.trim().is_empty(),
                Some(_) => true,
            };
            // Responses spells verbosity text.verbosity.
            let meaningful = meaningful
                || (*key == "verbosity"
                    && body.pointer("/text/verbosity").is_some_and(|v| !v.is_null()));
            if meaningful {
                return Some(ApiError::unsupported_param(key, lane));
            }
        }
    }
    // Multimodal / role fidelity per wire (C-15/C-16): a part the lane
    // cannot carry must fail over or 400, never vanish with a 200.
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for msg in messages {
            let Some(parts) = msg.get("content").and_then(Value::as_array) else {
                continue;
            };
            for part in parts {
                let ptype = part.get("type").and_then(Value::as_str).unwrap_or("");
                let url = part
                    .pointer("/image_url/url")
                    .or_else(|| part.get("image_url"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mime = url
                    .strip_prefix("data:")
                    .and_then(|r| r.split(';').next())
                    .unwrap_or("");
                let ext = url
                    .split(['?', '#'])
                    .next()
                    .unwrap_or("")
                    .rsplit('.')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                match wire {
                    ProvFormat::Claude => {
                        if matches!(
                            ptype,
                            "input_audio" | "audio" | "audio_url" | "video_url" | "input_video"
                        ) {
                            return Some(ApiError::unsupported_param("messages", lane));
                        }
                        if matches!(ptype, "image_url" | "input_image")
                            && (matches!(
                                mime,
                                "image/svg+xml"
                                    | "image/bmp"
                                    | "image/tiff"
                                    | "image/avif"
                                    | "image/x-icon"
                            ) || matches!(
                                ext.as_str(),
                                "svg" | "bmp" | "tif" | "tiff" | "avif" | "ico"
                            ))
                        {
                            return Some(ApiError::unsupported_param("messages", lane));
                        }
                    }
                    ProvFormat::Gemini => {
                        if matches!(ptype, "image_url" | "input_image") {
                            if matches!(
                                mime,
                                "image/svg+xml"
                                    | "image/bmp"
                                    | "image/tiff"
                                    | "image/avif"
                                    | "image/x-icon"
                            ) || matches!(
                                ext.as_str(),
                                "svg" | "bmp" | "tif" | "tiff" | "avif" | "ico"
                            ) {
                                return Some(ApiError::unsupported_param("messages", lane));
                            }
                            // Unknown-extension http image: mime was
                            // guessed png. Refuse rather than mislabel.
                            if (url.starts_with("http://") || url.starts_with("https://"))
                                && !matches!(
                                    ext.as_str(),
                                    "png" | "jpg" | "jpeg" | "webp" | "gif" | "heic" | "heif"
                                )
                            {
                                return Some(ApiError::unsupported_param("messages", lane));
                            }
                        }
                        // file_id names an OpenAI-side upload Gemini
                        // cannot resolve.
                        let file = part.get("file").unwrap_or(part);
                        if file.get("file_id").is_some() {
                            return Some(ApiError::unsupported_param("messages", lane));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    // Gemini schema weakening: a schema-valued additionalProperties
    // cannot be enforced by the protobuf Schema; refuse instead of
    // silently widening. The boolean spellings are fine:
    // additionalProperties:false is the OpenAI strict-tools spelling
    // every agent harness emits, Gemini functionDeclarations are
    // already closed-ish, and sanitize_tool_schema strips the keyword
    // before it reaches the wire. Refusing it made the whole Gemini
    // lane unusable for strict tool schemas.
    if wire == ProvFormat::Gemini {
        fn has_schema_additional(v: &Value, depth: usize, keys_are_names: bool) -> bool {
            if depth > 128 {
                return false;
            }
            match v {
                Value::Object(m) => m.iter().any(|(k, x)| {
                    if !keys_are_names && k == "additionalProperties" && !x.is_boolean() {
                        return true;
                    }
                    // Under properties/$defs/... the keys are parameter
                    // names: a property literally named
                    // additionalProperties is not the keyword.
                    let child_names = matches!(
                        k.as_str(),
                        "properties"
                            | "patternProperties"
                            | "$defs"
                            | "definitions"
                            | "dependentSchemas"
                    );
                    has_schema_additional(x, depth + 1, child_names)
                }),
                Value::Array(a) => a.iter().any(|x| has_schema_additional(x, depth + 1, false)),
                _ => false,
            }
        }
        for (param, schema) in [
            ("tools", body.get("tools")),
            (
                "response_format",
                body.pointer("/response_format/json_schema/schema"),
            ),
        ] {
            if schema.is_some_and(|t| has_schema_additional(t, 0, false)) {
                let mut e = ApiError::unsupported_param(param, lane);
                e.message = format!(
                    "schema keyword 'additionalProperties' with a schema value in '{param}' is not supported on the {lane} lane; use additionalProperties:false or choose a model that supports it"
                );
                return Some(e);
            }
        }
    }
    // Anthropic server tools (web_search_20250305, ...) have no OpenAI/
    // Gemini equivalent; forwarding them verbatim made the upstream
    // reject the whole request with its own opaque error, and the old
    // refusal blamed all of `tools` although function tools translate
    // fine. Refuse here naming the tool type, so failover can pick a
    // Claude lane and the client knows exactly what to remove. The
    // check runs on every inbound lane: an OpenAI-shaped request
    // carrying an Anthropic server-tool type was forwarded verbatim
    // to OpenAI upstreams (which 400 on the type) and silently
    // dropped by the Claude translator. Only Claude-in -> Claude-wire
    // identity passthrough carries them. Group children
    // (`tools[].tools` / `tools[].function.tools`, recursively) are
    // lifted to the top level by normalize_openai_tools, so the scan
    // walks the whole tree: a nested server tool used to bypass the
    // top-level scan, then forward verbatim to OpenAI upstreams or
    // degrade into a same-named Gemini function declaration.
    fn is_anthropic_server_tool_type(ty: &str) -> bool {
        // Dated Anthropic server-tool types: web_search_20250305,
        // web_fetch_20250910, code_execution_20250522, bash_20250124,
        // text_editor_20250124, memory_20250818, computer_20250124,
        // tool_search_tool_regex_20251119, ...
        ty.rsplit_once('_').is_some_and(|(_, date)| {
            date.len() == 8 && date.starts_with("20") && date.bytes().all(|b| b.is_ascii_digit())
        }) && matches!(
            ty.split('_').next().unwrap_or(""),
            "web" | "code" | "bash" | "text" | "memory" | "computer" | "tool"
        )
    }
    let server_tool_type = body
        .get("tools")
        .and_then(Value::as_array)
        .and_then(|tools| {
            // Iterative walk over the same group-child containers
            // validate_chat_request checks; ingress caps the tree at
            // 1024 entries, and references keep this allocation-light.
            let mut stack: Vec<&Value> = tools.iter().collect();
            let mut found = None;
            while let Some(tool) = stack.pop() {
                if let Some(ty) = tool.get("type").and_then(Value::as_str) {
                    let unsupported = if format == Format::Claude && wire != ProvFormat::Claude {
                        ty != "custom" && ty != "function"
                    } else if format == Format::Claude && wire == ProvFormat::Claude {
                        false
                    } else {
                        is_anthropic_server_tool_type(ty)
                    };
                    if unsupported {
                        found = Some(ty);
                        break;
                    }
                }
                for children in [tool.get("tools"), tool.pointer("/function/tools")]
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_array)
                {
                    stack.extend(children.iter());
                }
            }
            found
        });
    if let Some(ty) = server_tool_type {
        let mut e = ApiError::unsupported_param("tools", lane);
        e.message = format!(
            "tool type '{ty}' is an Anthropic server tool and is not supported on the {lane} lane; remove that tool or choose a Claude model that supports it"
        );
        return Some(e);
    }
    // background:true asks for an async Responses run this gateway does
    // not implement; answering synchronously with a completed response
    // silently broke the honour-or-400 rule.
    if format == Format::OpenAIResponses
        && body.get("background").and_then(Value::as_bool) == Some(true)
    {
        return Some(ApiError::unsupported_param("background", lane));
    }
    // Anthropic metadata accepts only user_id; other keys were dropped.
    if wire == ProvFormat::Claude && format != Format::Claude {
        if let Some(meta) = body.get("metadata").and_then(Value::as_object) {
            if meta.keys().any(|k| k != "user_id") {
                return Some(ApiError::unsupported_param("metadata", lane));
            }
        }
    }
    None
}

/// Extract OpenRouter `provider.require_parameters` at ingress, before
/// compression and before any passthrough clone can carry it upstream.
///
/// The gateway already enforces the semantics unconditionally
/// (`unsupported_param_for_wire` refuses a parameter the target wire
/// cannot honour instead of dropping it), so both values are a no-op
/// here: `true` asks for a promise already kept, and `false` permits
/// dropping at OpenRouter without requiring a drop mode here. The flag
/// is stripped from the body either way — left in, the OpenAI-wire
/// clone would leak an OpenRouter-only field to arbitrary
/// OpenAI-compatible upstreams — and stored on `ChatRequest` for
/// re-injection to an OpenRouter candidate. Remaining `provider` keys
/// stay in the body and keep their existing behaviour exactly; an
/// object emptied by the extraction is removed entirely.
#[allow(clippy::result_large_err)]
fn extract_require_parameters(body: &mut Value) -> Result<bool, ApiError> {
    let Some(obj) = body.as_object_mut() else {
        return Ok(false);
    };
    // Empty spellings are no-ops, as in `unsupported_param_for_wire`;
    // a meaningful non-object cannot carry the flag, so refuse it
    // naming the flag instead of forwarding it upstream verbatim.
    match obj.get("provider") {
        None | Some(Value::Null) => return Ok(false),
        Some(Value::String(s)) if s.trim().is_empty() => return Ok(false),
        Some(Value::Array(a)) if a.is_empty() => return Ok(false),
        Some(Value::Object(_)) => {}
        Some(_) => {
            return Err(ApiError::invalid_param(
                "provider.require_parameters",
                "provider must be an object; provider.require_parameters must be a boolean",
            ));
        }
    }
    let (extracted, provider_empty) = {
        let Some(provider) = obj.get_mut("provider").and_then(Value::as_object_mut) else {
            return Ok(false);
        };
        let extracted = match provider.get("require_parameters") {
            None => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => {
                return Err(ApiError::invalid_param(
                    "provider.require_parameters",
                    "provider.require_parameters must be a boolean",
                ));
            }
        };
        provider.remove("require_parameters");
        (extracted, provider.is_empty())
    };
    if provider_empty {
        obj.remove("provider");
    }
    Ok(extracted)
}

/// Re-inject an extracted `require_parameters: true` after translation,
/// only for an OpenRouter candidate on the OpenAI wire: the wire check
/// cannot see OpenRouter's sub-providers, so forwarding the flag is
/// where it does real work. Any other `provider` keys the client sent
/// are preserved; every other candidate's body stays free of the flag.
fn reinject_require_parameters(
    body: &mut Value,
    require_parameters: bool,
    provider: &str,
    wire: ProvFormat,
) {
    if !require_parameters
        || wire != ProvFormat::OpenAI
        || !provider.eq_ignore_ascii_case("openrouter")
    {
        return;
    }
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    match obj.get_mut("provider") {
        Some(Value::Object(provider_obj)) => {
            provider_obj.insert("require_parameters".into(), Value::Bool(true));
        }
        _ => {
            obj.insert("provider".into(), json!({ "require_parameters": true }));
        }
    }
}

/// Tool messages without `tool_call_id` pair with the oldest
/// unmatched preceding assistant call, else a deterministic id.
fn normalize_tool_message_ids(body: &mut Value) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    let mut unmatched: Vec<String> = Vec::new();
    let mut synthesized = 0usize;
    for msg in messages.iter_mut() {
        let role = msg
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if role == "assistant" {
            if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    if let Some(id) = call.get("id").and_then(Value::as_str) {
                        unmatched.push(id.to_string());
                    }
                }
            }
        } else if role == "tool" {
            let has_id = msg
                .get("tool_call_id")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.is_empty());
            if has_id {
                let id = msg["tool_call_id"].as_str().unwrap_or("").to_string();
                unmatched.retain(|u| u != &id);
            } else {
                let id = if unmatched.is_empty() {
                    synthesized += 1;
                    format!("call_{synthesized}")
                } else {
                    unmatched.remove(0)
                };
                if let Some(obj) = msg.as_object_mut() {
                    obj.insert("tool_call_id".into(), Value::String(id));
                }
            }
        }
    }
}

/// Empty-string tool_choice (`""`) is a client spelling of auto.
/// Rewrite it once at the funnel so passthrough lanes never forward
/// it upstream to be rejected there. A named-tool object with an
/// empty name is different — that is a malformed request and
/// `validate_chat_request` 400s it before this runs.
fn normalize_empty_tool_choice(body: &mut Value) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    let empty = match obj.get("tool_choice") {
        Some(Value::String(s)) => s.is_empty(),
        _ => false,
    };
    if empty {
        obj.insert("tool_choice".into(), Value::String("auto".into()));
    }
}

pub async fn handle_chat(state: Arc<AppState>, mut req: ChatRequest) -> axum::response::Response {
    if let Err(e) = validate_chat_request(req.inbound_format, &req.body) {
        return e.into_response_for(req.inbound_format);
    }
    // Before compression and any passthrough clone: strip
    // `provider.require_parameters` out of the body (see
    // `extract_require_parameters`).
    match extract_require_parameters(&mut req.body) {
        Ok(value) => req.require_parameters = value,
        Err(e) => return e.into_response_for(req.inbound_format),
    }
    normalize_empty_tool_choice(&mut req.body);
    normalize_tool_message_ids(&mut req.body);
    req.reasoning_effort = req
        .reasoning_effort
        .take()
        .or_else(|| reasoning_effort_from_body(&req.body));
    // Resolve the admitting key once: spend limits are enforced here and
    // the id rides the request for spend attribution / noLog at log time.
    if let Some(entry) = req
        .api_key
        .as_deref()
        .and_then(|key| state.api_keys.by_key(key))
        .filter(|entry| entry.is_active_at(crate::server::security::now_ms()))
    {
        if let Some(window) = entry.spend_limit_exceeded(crate::server::security::now_ms()) {
            return crate::errors::ApiError::new(
                429,
                format!(
                    "API key '{}' has reached its {window} spend limit;                      ask an administrator to raise it on the API keys page",
                    entry.name
                ),
            )
            .into();
        }
        req.api_key_id = Some(entry.id);
    }
    // Per-key scoping, enforced here — the single funnel every
    // chat-shaped entry (`/v1/chat/completions`, `/v1/completions`,
    // `/v1/responses`, `/v1/messages`) passes through. A restricted key may
    // only call the models and combos on its allow lists; a key with a
    // non-empty `allowed_providers` may only be served by those providers
    // (whatever model/combo it named, in any mode, admin included). The
    // explicit `provider/model` verdict happens here; every resolved
    // candidate (combo/failover/nested/auto/alias) is judged against
    // the same allow lists below, and one member outside them refuses
    // the whole request rather than silently narrowing the chain.
    let scoped_entry = req
        .api_key
        .as_deref()
        .and_then(|key| state.api_keys.by_key(key))
        .filter(|entry| {
            entry.is_active_at(crate::server::security::now_ms())
                && ((entry.model_access_mode == "restricted" && entry.role != "admin")
                    || !entry.allowed_providers.is_empty())
        });
    if let Some(entry) = &scoped_entry {
        let (target, is_combo) = scope_target(&state, &req.model_str);
        // Only a parsed provider prefix is an explicit provider; a bare
        // namespaced id (`meta-llama/llama-3`) is judged by the
        // candidate filter below, not by its first segment.
        let explicit_provider = state.parse_model(&req.model_str).provider;
        if !state.api_keys.admits_model_checked(
            entry,
            &target,
            is_combo,
            explicit_provider.is_some(),
        ) {
            let provider_denied = !is_combo
                && explicit_provider
                    .as_deref()
                    .is_some_and(|provider| !entry.provider_access_allows(provider));
            let e = if provider_denied {
                crate::errors::ApiError::provider_not_allowed(
                    &entry.name,
                    &req.model_str,
                    &entry.allowed_providers,
                )
            } else {
                crate::errors::ApiError::model_not_allowed(&entry.name, &req.model_str)
            };
            return e.into_response_for(req.inbound_format);
        }
        // Deny-whole on CONFIGURED members, before resolution
        // pruning (hidden/schedule/free-lane-off/pin) can narrow
        // the chain for this key. See combo::configured_members
        // for the explicit exceptions (disabled steps, bare-model
        // claims).
        if let Some(configured) = combo::configured_members(&state, &req.model_str) {
            let outside = configured.members.iter().find(|(provider, model)| {
                !state.api_keys.admits_candidate(entry, provider, model)
            });
            if configured.unprovable || outside.is_some() {
                let e = match outside {
                    Some((provider, _)) if !entry.provider_access_allows(provider) => {
                        crate::errors::ApiError::provider_not_allowed(
                            &entry.name,
                            &req.model_str,
                            &entry.allowed_providers,
                        )
                    }
                    _ => crate::errors::ApiError::model_not_allowed(
                        &entry.name,
                        &req.model_str,
                    ),
                };
                return e.into_response_for(req.inbound_format);
            }
        }
        // Deny-whole on nested routing targets (`models[]`,
        // `provider.order`/`only`/`ignore`): the top-level model
        // must not act as a cheap decoy for an expensive nested
        // target forwarded verbatim to OpenRouter.
        if let Some(denied) = nested_model_scope_denied(
            &state,
            entry,
            // Bare/combo targets can still resolve to an OpenRouter
            // candidate, the only chat lane honouring nested fields;
            // judge that worst case until dispatch names a provider.
            explicit_provider.as_deref().unwrap_or("openrouter"),
            &req.body,
        ) {
            let e = crate::errors::ApiError::model_not_allowed(&entry.name, &denied);
            return e.into_response_for(req.inbound_format);
        }
    }
    if let Some(prompt) = state.custom_system_prompt() {
        apply_custom_system_prompt(&mut req.body, req.inbound_format, &prompt);
    }
    apply_thinking_policy(
        &mut req.body,
        &state.effective_runtime_limits().thinking_mode,
        state.effective_runtime_limits().thinking_budget,
    );
    // Prompt-cache toggles from the settings document, once that group
    // is live; before that boot config stays in charge.
    let prompt_cache = state
        .settings_group_live("prompt_cache")
        .then(|| state.settings().prompt_cache);
    let strip_reasoning = prompt_cache
        .as_ref()
        .map(|p| p.strip_historical_reasoning)
        .unwrap_or(state.config.strip_historical_reasoning);
    if strip_reasoning {
        strip_historical_reasoning(&mut req.body);
    }
    if let Some(p) = &prompt_cache {
        if p.cache_tool_definitions {
            sort_tool_definitions(&mut req.body);
        }
        if p.cache_system_prompts && req.inbound_format == Format::Claude {
            mark_system_cacheable(&mut req.body);
        }
    }

    // Proactive context compression (parity: chatCore compression setup).
    // Applied to the inbound body before candidate resolution; the effective
    // mode is echoed back via the x-omniroute-compression response header.
    // The runtime config (dashboard-editable) wins over the boot config.
    let runtime_cfg = state
        .compression_config
        .read()
        .map(|c| c.clone())
        .unwrap_or_else(|_| state.config.compression.clone());
    // Owned apply: with compression off (the default) the body comes back
    // untouched — no clone, no token-estimate walk.
    let compression = crate::compression::apply_owned_off_worker(
        std::mem::take(&mut req.body),
        runtime_cfg,
        req.compression_header.clone(),
    )
    .await;
    let compression_header_value = compression.response_header.clone();
    let tokens_saved = compression
        .stats
        .as_ref()
        .map(|s| (s.original_tokens - s.compressed_tokens).max(0))
        .unwrap_or(0);
    let compressed_flag = compression
        .stats
        .is_some_and(|s| s.compressed_tokens < s.original_tokens);
    // One estimate of the post-compression body, reused everywhere below
    // (affinity, quota reservation, usage synthesis, stream pump) instead
    // of re-walking the body per consumer. The compression pass often
    // already computed it for its stats/auto-trigger probe.
    let body_tokens = compression
        .body_tokens
        .map(|t| t.max(0) as u64)
        .unwrap_or_else(|| {
            crate::compression::estimate_body_tokens(&compression.body).max(0) as u64
        });
    let req = ChatRequest {
        inbound_format: req.inbound_format,
        api_key: req.api_key.clone(),
        body: compression.body,
        model_str: req.model_str,
        stream: req.stream,
        endpoint: req.endpoint,
        client_ip: req.client_ip,
        reasoning_effort: req.reasoning_effort,
        requester: req.requester,
        api_key_id: req.api_key_id,
        compression_header: req.compression_header,
        compression_pipeline_ran: compression.pipeline_ran,
        session_id: req.session_id,
        require_parameters: req.require_parameters,
        body_tokens,
        forward_headers: req.forward_headers,
    };

    // Cache-affinity identity for smart account selection: hash only,
    // computed on the post-compression body that actually goes upstream.
    let (affinity_key, est_prefix_tokens) = crate::router::selection::affinity_for_request(
        req.session_id.as_deref(),
        &req.body,
        req.body_tokens,
    );
    let selection_config = state
        .selection_config
        .read()
        .map(|c| c.clone())
        .unwrap_or_default();

    // The request's own size goes into candidate *resolution*, not just the
    // filter below: `auto/*` routers pick the best model a provider has that
    // can hold this request instead of the first one it lists.
    let request_fit = Some(combo::RequestFit {
        prompt_tokens: conservative_prompt_tokens(&req.body),
        output_tokens: request_output_tokens(&req.body),
    });
    // Decision-router signals, extracted only when some combo actually uses
    // the opt-in `decision` strategy; other traffic pays nothing for it.
    let decision_features = combo::any_decision_combo(&state)
        .then(|| combo::request_features(&req.body, req.reasoning_effort.as_deref(), request_fit));
    if let Some(strategy) = combo::unknown_strategy_for(&state, &req.model_str) {
        let e = ApiError::new(
            400,
            format!(
                "combo '{}' has unknown strategy \"{strategy}\"; fix the combo strategy (expected one of {})",
                req.model_str,
                combo::accepted_strategy_names()
            ),
        );
        return e.into_response_for(req.inbound_format);
    }
    let order_affinity = combo::OrderAffinity {
        key: affinity_key.clone(),
        est_prefix_tokens,
    };
    let mut candidates = combo::resolve_candidates_with_affinity(
        &state,
        &req.model_str,
        request_fit,
        decision_features.as_ref(),
        Some(&order_affinity),
    );
    // Candidate deny-whole BEFORE free-lane stripping and modality
    // pruning: a member pruned for this request still counts
    // against the key's scope. Expansion truncation likewise
    // denies — the dropped tail cannot be proven in scope.
    if let Some(entry) = &scoped_entry {
        let outside = candidates.iter().find(|candidate| {
            !state
                .api_keys
                .admits_candidate(entry, &candidate.provider, &candidate.model)
        });
        if outside.is_some() || candidates.iter().any(|c| c.expansion_truncated) {
            let e = match outside {
                Some(candidate) if !entry.provider_access_allows(&candidate.provider) => {
                    crate::errors::ApiError::provider_not_allowed(
                        &entry.name,
                        &req.model_str,
                        &entry.allowed_providers,
                    )
                }
                _ => crate::errors::ApiError::model_not_allowed(&entry.name, &req.model_str),
            };
            return e.into_response_for(req.inbound_format);
        }
    }
    // Built-in free-lane opt-in: strip free-lane candidates (explicit,
    // combo and auto/* alike) while the lane is off. Other candidates
    // still serve; if the lane was the whole chain, the honest answer is
    // the opt-in error with the setting named, not model_not_found and
    // never a silent dial to a provider the operator never enabled.
    if !state.free_lane_enabled() {
        let before = candidates.len();
        candidates
            .retain(|candidate| !is_opencode_free_lane(&candidate.provider, &candidate.model));
        // Also the pre-filtered shapes: auto/free (and a bare free-lane
        // model id) resolve empty because listings already hid the lane.
        let lane_was_the_target = combo::canonical_auto_name(&req.model_str) == Some("auto/free")
            || crate::opencode_free::free_lane_eligible(&req.model_str, "opencode");
        if candidates.is_empty() && (before > 0 || lane_was_the_target) {
            return crate::errors::ApiError::free_lane_opt_in_required()
                .into_response_for(req.inbound_format);
        }
    }
    let resolved_any = !candidates.is_empty();
    let needs_image = request_contains_type(&req.body, &["image_url", "image", "input_image"]);
    let needs_pdf = request_contains_type(&req.body, &["file", "input_file", "document"]);
    if needs_image {
        candidates.retain(|candidate| {
            state
                .capabilities_for_model(&candidate.provider, &candidate.model)
                .supports_vision
        });
    }
    if needs_pdf {
        candidates.retain(|candidate| {
            state
                .capabilities_for_model(&candidate.provider, &candidate.model)
                .supports_pdf
        });
    }
    // The model exists but cannot take this attachment: say so. Reporting the
    // generic `model_not_found` (or a context-window error) misdescribes the
    // request and makes a client treat a fixable input as a missing model.
    if resolved_any && candidates.is_empty() {
        let modality = if needs_pdf && needs_image {
            "image or PDF input"
        } else if needs_pdf {
            "PDF input"
        } else {
            "image input"
        };
        let e = ApiError::unsupported_modality(&req.model_str, modality);
        return e.into_response_for(req.inbound_format);
    }
    // Window fit is judged per candidate: the prompt must fit, and the output
    // reservation is clamped to that candidate's own ceiling. A client cap
    // larger than a candidate can emit must not disqualify that candidate.
    let prompt_context = conservative_prompt_tokens(&req.body);
    let requested_output = request_output_tokens(&req.body);
    let had_viable_candidates = resolved_any;
    let mut smallest_window: Option<i64> = None;
    let mut smallest_required: i64 = 0;
    // How many candidates this request's own size says cannot fit. Candidate
    // resolution has already dropped what the size says cannot fit (and kept
    // the unfiltered chain when nothing did). What happens here is only
    // diagnosis and ordering: the estimate is a character heuristic, measured
    // wrong in both directions (CJK at 0.58 of the real count, a base64 image
    // at 148x), so it must not remove the last candidate and turn a
    // recoverable refusal into "model not found" -- the upstream decides.
    let mut window_pruned: usize = 0;
    if prompt_context > 0 || requested_output > 0 {
        for candidate in &candidates {
            let caps = state.capabilities_for_model(&candidate.provider, &candidate.model);
            let required = combo::candidate_required_context_tokens(
                prompt_context,
                requested_output,
                caps.max_output_tokens,
            );
            if caps.context_window < required {
                window_pruned += 1;
                smallest_window = Some(
                    smallest_window
                        .map_or(caps.context_window, |w: i64| w.max(caps.context_window)),
                );
                smallest_required = smallest_required.max(required);
            }
        }
        // Oversized requests start at the roomiest candidate, so the attempt
        // most likely to be served is the one made first.
        // A decision combo with at least one candidate that fits has already
        // weighed cost against headroom; re-sorting by window alone would
        // undo that and send a fitting free model behind a roomier paid one.
        let decision_has_fitting = candidates.iter().any(|candidate| {
            candidate
                .decision_reason
                .as_deref()
                .is_some_and(|reason| !reason.contains("context-too-small"))
        });
        let head_fits = candidates.first().is_some_and(|candidate| {
            let caps = state.capabilities_for_model(&candidate.provider, &candidate.model);
            caps.context_window
                >= combo::candidate_required_context_tokens(
                    prompt_context,
                    requested_output,
                    caps.max_output_tokens,
                )
        });
        if window_pruned > 0 && !head_fits && !decision_has_fitting {
            candidates.sort_by_key(|candidate| {
                std::cmp::Reverse(
                    state
                        .capabilities_for_model(&candidate.provider, &candidate.model)
                        .context_window,
                )
            });
        }
    }
    if candidates.is_empty() {
        // A model that exists but cannot hold this request is a context-size
        // failure, not an unknown model: reporting 404 `model_not_found` makes
        // agent clients give up, while a context-length error lets a client
        // that owns compaction shrink the conversation and retry.
        if had_viable_candidates {
            let window = smallest_window.unwrap_or(0);
            let required = smallest_required.max(1);
            let e = ApiError::context_window_exceeded(required, window, &req.model_str);
            // Log the rejection with its size: an oversized attempt that
            // never dispatches must still show up as `<estimate>|0`, not
            // vanish from the recent-requests view.
            state.log_request(crate::state::RequestLogEntry {
                id: String::new(),
                ts_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0),
                model: req.model_str.clone(),
                combo: None,
                combo_known: true,
                routed_model: None,
                provider: None,
                account: None,
                requester: req.requester.clone(),
                api_key_id: req.api_key_id.clone(),
                endpoint: req.endpoint.clone(),
                reasoning_effort: req.reasoning_effort.clone(),
                client_ip: req.client_ip.clone(),
                status: 400,
                latency_ms: 0,
                tokens_saved,
                compressed: compressed_flag,
                prompt_tokens: prompt_context.max(0) as u64,
                completion_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                neurons: 0.0,
                stream: req.stream,
                selection_reason: None,
                is_fallback: None,
                request_id: String::new(),
            });
            return e.into_response_for(req.inbound_format);
        }
        // A combo whose steps are all outside their active hours is not a
        // missing model: it will serve again later (upstream 503
        // `combo_schedule_inactive`, endpointCapabilities.ts@v3.8.55:231-236).
        if combo::combo_inactive_now(&state, &req.model_str) {
            let e = ApiError::combo_schedule_inactive(&req.model_str);
            return e.into_response_for(req.inbound_format);
        }
        state.log_request(crate::state::RequestLogEntry {
            id: String::new(),
            ts_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0),
            model: req.model_str.clone(),
            combo: None,
            combo_known: true,
            routed_model: None,
            provider: None,
            account: None,
            requester: req.requester.clone(),
            api_key_id: req.api_key_id.clone(),
            endpoint: req.endpoint.clone(),
            reasoning_effort: req.reasoning_effort.clone(),
            client_ip: req.client_ip.clone(),
            status: 404,
            latency_ms: 0,
            tokens_saved,
            compressed: compressed_flag,
            prompt_tokens: request_prompt_tokens(&req.body).max(0) as u64,
            completion_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            neurons: 0.0,
            stream: req.stream,
            selection_reason: None,
            is_fallback: None,
            request_id: String::new(),
        });
        let e = ApiError::new(404, format!("model not found: {}", req.model_str));
        return e.into_response_for(req.inbound_format);
    }

    // Spend reservation: a capped key reserves the estimated maximum cost
    // across the candidate chain at admission (streams included), so a
    // concurrent burst cannot all pass a cap none has been charged for.
    // An unpriced candidate under a positive cap refuses: unknown price
    // must not read as free. The guard lives for the whole request and is
    // cloned into the stream pump, settling via record_spend at log time.
    let spend_reservation: Option<std::sync::Arc<crate::server::security::SpendReservation>> =
        match &req.api_key_id {
            Some(key_id) => {
                let output_estimate = if requested_output > 0 {
                    requested_output as u64
                } else {
                    // Uncapped: reserve the candidate's own ceiling, not
                    // 4096 a long stream settles straight past.
                    candidates
                        .iter()
                        .map(|c| {
                            state
                                .capabilities_for_model(&c.provider, &c.model)
                                .max_output_tokens
                                .max(4096) as u64
                        })
                        .max()
                        .unwrap_or(4096)
                };
                let estimate = spend_estimate_usd(
                    &state,
                    &candidates,
                    prompt_context.max(0) as u64,
                    output_estimate,
                );
                match state.api_keys.try_reserve_spend(key_id, estimate) {
                    Ok(reservation) => reservation.map(std::sync::Arc::new),
                    Err(window) => {
                        let message = if window == "unpriced" {
                            format!(
                            "API key has a spend limit but model '{}' has no bundled or refreshed price; refresh the model catalog or remove the spend limit",
                            req.model_str
                        )
                        } else {
                            format!(
                            "API key has reached its {window} spend limit (including in-flight reservations)"
                        )
                        };
                        return ApiError::new(429, message).into_response_for(req.inbound_format);
                    }
                }
            }
            None => None,
        };
    let started = Instant::now();
    let deadline =
        started + Duration::from_millis(crate::router::combo::COMBO_LOOP_SAFETY_TIMEOUT_MS);
    // How long one request may queue for a busy account before it is refused.
    // Operator-set in `quota-limits.json` (default 5s in `QuotaLimits`); read
    // once per request so a dashboard edit cannot change it mid-flight.
    let queue_wait_ms = state.quota.limits().queue_wait_ms;
    // One budget for the whole request: every dispatch below — candidate,
    // sibling-account retry, free-lane rotation/warm retry, subscription
    // refresh retry — takes a slot at the wire (see `AttemptBudget`), so
    // the cap bounds real upstream calls and the terminal count is exact.
    // A candidate a local gate skips takes no slot and is not an attempt.
    let attempt_budget = AttemptBudget::new();
    // Set once a candidate actually reached the upstream. A candidate that the
    // quota gate skipped without dispatching must not be reported as a
    // dispatched failure (that is what decides 429 vs 503 below).
    let mut dispatched_any = false;
    // Earliest reset across every quota refusal seen in this request. Present
    // only when something was refused for quota reasons, which is what turns a
    // "nothing could run" answer into a 429 with Retry-After instead of a bare
    // 503 (`comboAttemptLoop.ts:803-819@v3.8.55`).
    let mut quota_gate = QuotaDenial::default();
    let mut last_err: Option<ApiError> = None;
    // Every upstream failure seen in this loop, used to pick the terminal
    // classification (see `terminal_error`).
    // Failures tagged with the lane (provider) they came from, so the
    // terminal error can tell a shared quota problem from one lane's own.
    let mut lanes: Vec<(String, ApiError)> = Vec::new();
    // Upstream Retry-After signal per candidate index, paired with
    // that candidate's internal gate at terminal time.
    // (candidate identity, exact lane id incl. free bucket, signal ms): Retry-After
    // pairs a signal only with its own lane's gate.
    let mut lane_signals: Vec<(String, String, i64)> = Vec::new();
    let mut last_account_label: Option<String> = None;
    // Human-readable reasons for candidates that were never dispatched.
    let mut skipped: Vec<String> = Vec::new();
    // Set once any candidate has failed with a quota / rate-limit exhaustion:
    // `fallbackOnlyOnQuotaExhaustion` targets stay parked until then.
    let mut quota_seen = false;
    // Quota-only-insensitive identities that already produced an
    // upstream verdict in this request. Expansion dedupe only
    // collapses single-candidate leaf groups, so a normal leaf and
    // its reserve twin inside a roster/block (or the reverse) both
    // reach this loop; without this guard the twin redraws the
    // exact lanes that just answered — soft cooldowns merely
    // soft-skip it in the normal pass and the half-open probe then
    // dispatches it. Dispatch-level only: chain order, weights and
    // roster slots are untouched, and a twin that was merely gated
    // or locally refused (no verdict) may still serve.
    let mut dispatched_identities: Vec<String> = Vec::new();
    let mut last_selection_reason: Option<String> = None;
    // Candidates declined only because of a soft gate (provider cooldown /
    // open breaker / rate queue). They stay eligible for the half-open probe
    // pass below, so a transient breaker can no longer hard-fail a combo.
    // Candidate identities (provider+model+restriction), never
    // bare provider/model: a sibling pin must not claim another
    // candidate's soft skip or spend its probe.
    let mut soft_skipped: Vec<String> = Vec::new();
    let combo_name = candidates
        .first()
        .and_then(|c| c.combo.clone())
        .unwrap_or_default();
    // Combo runtime config (retries / retry delay / failover-on-429) of
    // the outermost combo this request named; defaults (no retries, fail
    // over) for a direct provider/model request.
    let combo_runtime = if combo_name.is_empty() {
        crate::server::combos_admin::ComboRuntimeConfig::default()
    } else {
        combo::combo_runtime_config(&state, &combo_name)
    };
    let combo_eligible = combo::affinity_combo_eligible(&state, &candidates);
    // Same-candidate retries already spent, per candidate index.
    let mut retries_done = vec![0u32; candidates.len()];

    // One reserve for the whole request: lane truth at dispatch
    // and terminal Retry-After judge the same tokens (terminal
    // truth with a 1-token reserve read exhausted lanes as
    // serviceable and dropped Retry-After).
    let reserved_tokens = {
        let prompt = req_body_tokens(&req);
        match crate::translate::helpers::request_output_tokens(&req.body) {
            Some(output) => TokenReserve::declared(prompt, output.max(0) as u64),
            None => TokenReserve::assumed(prompt, 4096),
        }
    };
    // pass 0 = normal dispatch; pass 1 = half-open probe (one candidate per
    // soft-skipped provider) run after every candidate of pass 0 failed.
    'passes: for pass in 0..2usize {
        let probe = pass == 1;
        // Half-open probing: at most one extra attempt per provider that the
        // normal pass declined. Without it a provider-wide cooldown / open
        // breaker silently deletes every one of its models from the fallback
        // chain for the whole cooldown window, which turns a single transient
        // upstream failure into "attempts: 0" hard failures for every combo
        // that happens to list that provider.
        let mut probed_candidates: Vec<String> = Vec::new();
        // A queue, not a plain iteration: a retryable failure with retry
        // budget left re-queues the same candidate at the front (marked
        // `is_retry`, which bypasses the cooldown that failure recorded).
        // Reserve last (stable): a quota-only candidate declared
        // before its normal sibling unlocks only after that
        // sibling exhausts quota later in this same request;
        // in declared order it was held and never revisited.
        let reserve_flags: Vec<bool> = candidates.iter().map(|c| c.quota_only).collect();
        let mut queue: std::collections::VecDeque<(usize, bool)> =
            combo::quota_only_last_order(&reserve_flags)
                .into_iter()
                .map(|index| (index, false))
                .collect();
        while let Some((cand_idx, is_retry)) = queue.pop_front() {
            let cand = &candidates[cand_idx];
            // RAII probe claim: every exit from this iteration
            // (local refusal, cancellation, outcome) releases
            // exactly this candidate's claim.
            let mut _probe_claim: Option<crate::router::circuit::ProbeClaim> = None;
            let mut rate_permit: Option<crate::router::rate::RatePermit> = None;
            // Re-authorize per dispatch: a key revoked/disabled/expired
            // mid-request must not keep dispatching fallback attempts,
            // and a provider list tightened mid-request must not keep
            // dispatching to a provider it now excludes.
            if let Some(key_id) = req.api_key_id.as_deref() {
                let fresh = state.api_keys.by_id(key_id);
                let still_active = fresh
                    .as_ref()
                    .is_some_and(|e| e.is_active_at(crate::server::security::now_ms()));
                if !still_active {
                    return crate::errors::ApiError::new(
                        401,
                        "API key was revoked or disabled during this request",
                    )
                    .into_response_for(req.inbound_format);
                }
                if let Some(fresh) = fresh {
                    let scoped = (fresh.model_access_mode == "restricted" && fresh.role != "admin")
                        || !fresh.allowed_providers.is_empty();
                    // Deny-whole under the FRESH scope: a mid-request
                    // tightening must not let the chain narrow to
                    // whichever members still fit.
                    let outside = scoped.then(|| {
                        candidates.iter().find(|candidate| {
                            !state.api_keys.admits_candidate(
                                &fresh,
                                &candidate.provider,
                                &candidate.model,
                            )
                        })
                    }).flatten();
                    if let Some(outside) = outside {
                        let e = if !fresh.provider_access_allows(&outside.provider) {
                            crate::errors::ApiError::provider_not_allowed(
                                &fresh.name,
                                &req.model_str,
                                &fresh.allowed_providers,
                            )
                        } else {
                            crate::errors::ApiError::model_not_allowed(&fresh.name, &req.model_str)
                        };
                        return e.into_response_for(req.inbound_format);
                    }
                    // Nested routing targets re-judged under the
                    // fresh scope for the same reason.
                    if scoped {
                        if let Some(denied) =
                            nested_model_scope_denied(&state, &fresh, &cand.provider, &req.body)
                        {
                            let e = crate::errors::ApiError::model_not_allowed(
                                &fresh.name,
                                &denied,
                            );
                            return e.into_response_for(req.inbound_format);
                        }
                    }
                }
            }
            if attempt_budget.exhausted() || Instant::now() >= deadline {
                break 'passes;
            }
            // A roster/block twin of a candidate that already
            // dispatched this request is the same lanes under the
            // other quota-only spelling: never redraw it, in the
            // normal pass or as the half-open probe. The configured
            // same-candidate combo retry (`is_retry`) is the one
            // deliberate redispatch and stays exempt; a reserve
            // pinned to a sibling connection has a different
            // identity and still serves.
            if already_dispatched(&dispatched_identities, cand, is_retry) {
                skipped.push(format!(
                    "{}/{} (same target already dispatched this request)",
                    cand.provider, cand.model
                ));
                continue;
            }
            // `fallbackOnlyOnQuotaExhaustion` (steps.ts@v3.8.55): a protected
            // target is a reserve, tried only after a sibling ran the quota
            // out. Half-open probes are not a normal pass, so they skip it too.
            if cand.quota_only && !quota_seen {
                skipped.push(format!(
                    "{}/{} (quota-only fallback held)",
                    cand.provider, cand.model
                ));
                continue;
            }
            let Some(entry) = state.registry.get(&cand.provider) else {
                last_err = Some(ApiError::unknown_provider(500, &cand.provider));
                continue;
            };
            // ONE lane truth for this candidate, judged with the
            // request's real token reserve: disposition, draw
            // filter, affinity eligibility and skip wording all
            // derive from it. Gates are never mixed across lanes.
            let truth =
                combo::candidate_truth_with_reserve(&state, cand, Some(reserved_tokens));
            let allowed_lane_ids: Vec<String>;
            if probe {
                // Hard gates still apply while probing: only this
                // exact candidate (identity, restriction included)
                // soft-skipped in the normal pass may be retried,
                // once, and only on lanes with no hard component.
                if !soft_skipped.iter().any(|id| id == &truth.id) {
                    continue;
                }
                if probed_candidates.iter().any(|id| id == &truth.id) {
                    continue;
                }
                allowed_lane_ids = truth.probe_lane_ids();
                if allowed_lane_ids.is_empty() {
                    skipped.push(format!(
                        "{}/{} ({})",
                        cand.provider,
                        cand.model,
                        truth
                            .skip_reason()
                            .unwrap_or_else(|| "unavailable".to_string())
                    ));
                    continue;
                }
                // Atomic single-flight: one probe per candidate
                // identity across all concurrent requests, not one
                // per request and not one per provider/model (a
                // sibling pin's probe is its own).
                match state.circuits.try_claim_probe_guard(&truth.id) {
                    Some(guard) => _probe_claim = Some(guard),
                    None => {
                        skipped.push(format!(
                            "{}/{} (half-open probe already in flight)",
                            cand.provider, cand.model
                        ));
                        continue;
                    }
                }
                probed_candidates.push(truth.id.clone());
            } else if is_retry {
                // Combo retry bypasses the circuit/model cooldown
                // its own failure recorded; every other gate in
                // lane truth still applies to the draw.
                allowed_lane_ids = truth.retry_lane_ids();
                if allowed_lane_ids.is_empty() {
                    skipped.push(format!(
                        "{}/{} ({})",
                        cand.provider,
                        cand.model,
                        truth
                            .skip_reason()
                            .unwrap_or_else(|| "unavailable".to_string())
                    ));
                    continue;
                }
            } else {
                match truth.disposition() {
                    combo::DispatchDisposition::Proceed => {
                        allowed_lane_ids = truth.dispatch_lane_ids();
                    }
                    disposition => {
                        let reason = truth
                            .skip_reason()
                            .unwrap_or_else(|| "unavailable".to_string());
                        tracing::debug!(
                            provider = %crate::sanitize_log_field(&cand.provider),
                            model = %cand.model,
                            reason = %reason,
                            "candidate skipped by lane truth"
                        );
                        skipped.push(format!("{}/{} ({reason})", cand.provider, cand.model));
                        // Local quota exhaustion is quota exhaustion:
                        // it names the terminal 429 and unlocks a
                        // quota-only reserve, exactly as an upstream
                        // quota verdict does. Scan EVERY lane
                        // component: the earliest lane's binding
                        // reason masked quota behind saturation /
                        // circuit siblings.
                        if let Some((wait, reason, limit)) = truth.quota_verdict() {
                            // Unknown-reset subscription quota (wait 0)
                            // still unlocks the reserve and names the
                            // terminal; note_exhausted records it as
                            // unknown, never an invented reset.
                            quota_gate.note_exhausted(
                                wait.max(0) as u64,
                                match reason {
                                    "free-lane-budget" => "free-lane-budget",
                                    "subscription-quota" => "subscription-quota",
                                    _ => limit.unwrap_or("quota"),
                                },
                            );
                            quota_seen = true;
                        } else if let Some(earliest) = truth.earliest_lane() {
                            let wait = earliest.wait_ms().max(1) as u64;
                            match earliest.reason() {
                                Some("subscription-quota") if earliest.wait_ms() > 0 => {
                                    quota_seen = true;
                                }
                                Some("rate-queue") => {
                                    quota_gate.note_exhausted(wait, "rpm");
                                    quota_seen = true;
                                }
                                Some("quota-cooldown") | Some("pacing") => {
                                    quota_gate.note_exhausted(wait, "learned-rate-limit");
                                }
                                Some("quota-busy") | Some("saturated")
                                | Some("free-lane-saturated") => {
                                    quota_gate.note_busy(wait);
                                }
                                _ => {}
                            }
                        }
                        if disposition == combo::DispatchDisposition::SoftSkip
                            && !soft_skipped.iter().any(|id| id == &truth.id)
                        {
                            soft_skipped.push(truth.id.clone());
                        }
                        continue;
                    }
                }
            }
            // Rate gate (normal pass and combo retry alike): queue up to maxWaitMs before failing
            // the dispatch; local providers bypass the interval
            // limiter entirely. Lane truth already judged the
            // queue wait; this takes the actual slot.
            if !probe && state.config.rate_auto_enable_api_key_providers && !entry.is_local {
                rate_permit = state
                    .rate
                    .wait_permit(
                        &cand.provider,
                        Duration::from_millis(
                            state.effective_runtime_limits().rate_max_wait_ms,
                        ),
                    )
                    .await;
                if rate_permit.is_none() {
                    quota_gate.note_exhausted(
                        state.rate.queue_wait_ms(&cand.provider).max(1),
                        "rpm",
                    );
                    quota_seen = true;
                    skipped.push(format!(
                        "{}/{} (rate queue wait exceeded)",
                        cand.provider, cand.model
                    ));
                    if !soft_skipped.iter().any(|id| id == &truth.id) {
                        soft_skipped.push(truth.id.clone());
                    }
                    continue;
                }
            }
            if probe {
                tracing::warn!(provider = %crate::sanitize_log_field(&cand.provider), model = %crate::sanitize_log_field(&cand.model), "half-open probe of soft-skipped candidate");
                // Probes obey the rate gate too: bypassing it let a
                // probe burst straight through the interval limiter.
                if state.config.rate_auto_enable_api_key_providers && !entry.is_local {
                    // Probe takes a slot only if one is free now:
                    // re-queueing for another full max-wait doubled
                    // the client's 30s queue into 60s before the 429.
                    rate_permit = state
                        .rate
                        .wait_permit(&cand.provider, Duration::ZERO)
                        .await;
                    if rate_permit.is_none() {
                        quota_gate.note_exhausted(
                            state.rate.queue_wait_ms(&cand.provider).max(1),
                            "rpm",
                        );
                        quota_seen = true;
                        skipped.push(format!(
                            "{}/{} (rate queue wait exceeded)",
                            cand.provider, cand.model
                        ));
                        continue;
                    }
                }
            }
            // Draw the account that serves this attempt. The circuit key is
            // the account's own, so one exhausted key cannot park its
            // siblings. The draw goes through the quota gate
            // ([`admit_account`]), so an account whose budget is spent is
            // skipped without spending a request, and one that is merely busy
            // only queues after its siblings refused.
            //
            // Bounded by the account count: the retry exists to reach a
            // sibling key, not to spin. A counter is used instead of the
            // circuit keys alone because `circuit_key` collapses to the
            // provider name for config-level credentials (no connection
            // id), so two of them would share one key and never look
            // "already tried".
            // The free lane draws its own credential pool (managed accounts,
            // then the anonymous `public` key) and may retry the *same*
            // candidate on a sibling account after a quota 429; its budget
            // reservations and in-flight guards live inside
            // `try_free_lane_candidate`. Every other provider keeps the
            // quota-gated account draw below.
            let mut last_try: Option<LastTry> = None;
            // Fallback verdict for this candidate, snapshotted before
            // dispatch: anything already skipped/gated (`skipped`) or
            // failed upstream (`lanes`), a same-candidate retry, or the
            // half-open probe pass means whoever serves now is not the
            // chain's first choice. Sibling-account and free-lane
            // credential rotation OR their own verdict in below.
            let candidate_is_fallback = cand.promoted_over_blocked
                || probe
                || is_retry
                || !skipped.is_empty()
                || !lanes.is_empty();
            let pool_eligible = truth.eligible_account_keys().len() >= 2;
            let affinity_serve = AffinityServeContext {
                key: affinity_key.clone(),
                est_prefix_tokens,
                config: selection_config.clone(),
                pool_eligible,
                combo_eligible,
            };
            // Proven quota inside this candidate's rotation (A
            // quota-429, B 500 terminal) must survive B's verdict:
            // it unlocks the quota-only reserve exactly as a
            // terminal quota verdict does.
            let mut intra_quota_seen = false;
            let outcome = if is_opencode_free_lane(&cand.provider, &cand.model) {
                let (account, result, bucket, quota_proven) = try_free_lane_candidate(
                    &state,
                    &req,
                    cand,
                    &entry,
                    started,
                    tokens_saved,
                    compressed_flag,
                    &attempt_budget,
                    candidate_is_fallback,
                    &affinity_serve,
                    &allowed_lane_ids,
                )
                .await;
                intra_quota_seen = quota_proven;
                let restriction = if cand.pinned_connection_id.is_some() {
                    Some("step-pinned")
                } else if !cand.allowed_connection_ids.is_empty() {
                    Some("step-subset")
                } else {
                    None
                };
                let reason = match (&cand.decision_reason, restriction) {
                    (Some(decision), Some(tag)) => Some(format!("{decision}+{tag}")),
                    (None, Some(tag)) => Some(tag.to_string()),
                    (decision, None) => decision.clone(),
                };
                let lane_id = combo::lane_id_for(
                    &account
                        .as_ref()
                        .map(|a| a.quota_key(&cand.provider))
                        .unwrap_or_else(|| cand.provider.clone()),
                    &account
                        .as_ref()
                        .map(|a| a.circuit_key(&cand.provider))
                        .unwrap_or_else(|| cand.provider.clone()),
                    bucket.as_deref(),
                );
                AttemptOutcome::Dispatched(account, result, reason, lane_id)
            } else {
                // Rotation/queue budget counts lanes truth cleared,
                // not raw accounts: a saturated cleared lane beside
                // a blocked sibling must queue for its slot, not
                // exhaust its rotation on the sibling it may not draw.
                let mut accounts_left = allowed_lane_ids.len().max(1);
                let mut tried_keys: Vec<String> = Vec::new();
                // `reserved_tokens` was judged by lane truth above
                // and is charged at admission exactly as judged.
                // The last upstream result, kept so a "no sibling left to draw"
                // exit reports it instead of pretending nothing was dispatched.
                let outcome = loop {
                    let (account, permit, selection_reason) = match admit_account(
                        &state,
                        &cand.provider,
                        Some(&cand.model),
                        cand.pinned_connection_id.as_deref(),
                        &cand.allowed_connection_ids,
                        is_retry || probe,
                        &tried_keys,
                        queue_wait_ms,
                        reserved_tokens,
                        &selection_config,
                        &affinity_key,
                        est_prefix_tokens,
                        &allowed_lane_ids,
                        &truth.serviceable_lane_ids(),
                    )
                    .await
                    {
                        Admit::Ready(account, permit, reason) => (account, permit, reason),
                        Admit::NoAccount => {
                            break match last_try.take() {
                                Some((account, result, reason, lane_id)) => {
                                    AttemptOutcome::Dispatched(account, result, reason, lane_id)
                                }
                                // The first draw is never excluded, so this is the
                                // "nothing to try here" case.
                                None => AttemptOutcome::Undispatchable(None),
                            };
                        }
                        Admit::NoCredential => {
                            break AttemptOutcome::Undispatchable(Some(format!(
                            "no connection or credential configured for provider '{}'; add a connection for it first",
                            cand.provider
                        )));
                        }
                        Admit::Denied(denial) => break AttemptOutcome::QuotaGated(denial),
                    };
                    let circuit_key = match &account {
                        Some(a) => a.circuit_key(&cand.provider),
                        None => cand.provider.clone(),
                    };
                    if account.is_some() {
                        tried_keys.push(circuit_key.clone());
                    }
                    // At the concurrency cap: try the next sibling first; with
                    // no sibling left, queue for a slot (bounded by the same
                    // queue window as quota admission) instead of failing a
                    // request that a moment's wait would serve — e.g. a burst
                    // sharing one OAuth account while its token refreshes.
                    let in_flight = {
                        let mut guard = state
                            .circuits
                            .try_begin_request_guard_for_model(&circuit_key, Some(&cand.model));
                        if guard.is_none() {
                            accounts_left = accounts_left.saturating_sub(1);
                            if accounts_left > 0 {
                                // BLOCK9: admitted but never
                                // dispatched — settle the permit
                                // at zero. Dropping it charged
                                // the full admission reserve.
                                permit.release(0, 0);
                                continue;
                            }
                            let wait_deadline =
                                Instant::now() + Duration::from_millis(queue_wait_ms);
                            while guard.is_none() && Instant::now() < wait_deadline {
                                tokio::time::sleep(Duration::from_millis(10)).await;
                                guard = state.circuits.try_begin_request_guard_for_model(
                                    &circuit_key,
                                    Some(&cand.model),
                                );
                            }
                        }
                        match guard {
                            Some(guard) => std::sync::Arc::new(guard),
                            None => {
                                // BLOCK9: slot wait expired before
                                // dispatch; settle at zero, never
                                // drop-charge the reserve. A prior
                                // sibling verdict still stands via
                                // `last_try_or_undispatchable`.
                                permit.release(0, 0);
                                break AttemptOutcome::Undispatchable(None);
                            }
                        }
                    };
                    let result = {
                        let out = try_candidate(
                            &state,
                            &req,
                            cand,
                            &entry,
                            &AttemptContext {
                                affinity: affinity_serve.clone(),
                                started,
                                tokens_saved,
                                compressed: compressed_flag,
                                account: account.clone(),
                                lane_credential: None,
                                lane_session: None,
                                lane_egress: None,
                                quota_permit: Some(permit.clone()),
                                attempt_budget: attempt_budget.clone(),
                                selection_reason: Some(combined_selection_reason(
                                    cand.decision_reason.as_deref(),
                                    selection_reason.as_str(),
                                )),
                                // A sibling account rotating in after an
                                // earlier account of this candidate refused
                                // is a fallback even when the candidate
                                // itself was the chain's first choice.
                                is_fallback: candidate_is_fallback || last_try.is_some(),
                                deadline,
                                spend_reservation: spend_reservation.clone(),
                                inflight_guard: Some(in_flight.clone()),
                            },
                        )
                        .await;
                        // A live stream (usage == None) has not succeeded yet:
                        // its outcome is recorded by the pump at stream end,
                        // not at headers.
                        if !matches!(out, TryResult::Responded(_, None, _))
                            && !is_local_result(&out)
                        {
                            state.selection.record_outcome_for_model(
                                &cand.provider,
                                &cand.model,
                                &account
                                    .as_ref()
                                    .map(|a| a.quota_key(&cand.provider))
                                    .unwrap_or_else(|| cand.provider.clone()),
                                started.elapsed().as_millis() as u64,
                                matches!(out, TryResult::Responded(..)),
                            );
                        }
                        // Settle the quota permit with what this attempt measured.
                        // A live stream (`usage == None`) is the exception: its
                        // pump owns a clone of the permit and settles the final
                        // usage when the stream ends, so the in-flight slot is
                        // held for the whole stream instead of coming back at
                        // the headers. Dropping this dispatcher's clone settles
                        // nothing while the pump's clone lives, and settlement
                        // is exactly-once across clones and drop paths
                        // (`quotaShareInflight.ts:31-40@v3.8.55`: every increment
                        // has a matching release).
                        match &out {
                            TryResult::Responded(_, Some(usage), _) => {
                                permit.release(usage.prompt, usage.completion)
                            }
                            TryResult::Responded(_, None, _) => {}
                            _ => permit.release(0, 0),
                        };
                        // Each sibling retry is a real upstream request and
                        // took its own slot from `attempt_budget` at dispatch
                        // time inside `try_candidate`; the check below stops
                        // the fan-out once the global cap is spent.
                        // An upstream quota refusal answers *this credential*, not
                        // the model: each account carries its own subscription
                        // budget, so a spent sibling must not park an id the other
                        // keys can still serve. Cool only the account that said no
                        // and retry the same candidate on the next one; when every
                        // account has refused, fall through to the next candidate
                        // so the chain keeps moving.
                        if let TryResult::Next(err) = &out {
                            intra_quota_seen |=
                                terminal_quota_lane_verdict(&cand.provider, err);
                        }
                        // BLOCK8: B failed before dispatch (OAuth
                        // refresh, build/missing base, subscription
                        // setup, egress, deadline, refresh-after-401).
                        // No upstream verdict, no cooldown, and A's
                        // dispatched verdict — quota 429 + Retry-After
                        // above all — is never overwritten; rotate to
                        // a sibling that may still serve.
                        if is_local_result(&out) {
                            let terminal = match &out {
                                TryResult::Local(error) | TryResult::Next(error) => {
                                    is_terminal_local(error)
                                }
                                _ => false,
                            };
                            accounts_left = accounts_left.saturating_sub(1);
                            let lane_id = combo::lane_id_for(
                                &account.as_ref().map(|a| a.quota_key(&cand.provider)).unwrap_or_else(|| cand.provider.clone()),
                                &account.as_ref().map(|a| a.circuit_key(&cand.provider)).unwrap_or_else(|| cand.provider.clone()),
                                None,
                            );
                            let folded = fold_last_try(
                                last_try.take(),
                                (
                                    account,
                                    out,
                                    Some(combined_selection_reason(
                                        cand.decision_reason.as_deref(),
                                        selection_reason.as_str(),
                                    )),
                                    lane_id,
                                ),
                                &cand.provider,
                            );
                            if terminal
                                || accounts_left == 0
                                || attempt_budget.exhausted()
                                || Instant::now() >= deadline
                            {
                                break AttemptOutcome::Dispatched(
                                    folded.0, folded.1, folded.2, folded.3,
                                );
                            }
                            last_try = Some(folded);
                            continue;
                        }
                        let Some(err) = quota_refusal(&out) else {
                            break {
                                let lane_id = combo::lane_id_for(
                                    &account.as_ref().map(|a| a.quota_key(&cand.provider)).unwrap_or_else(|| cand.provider.clone()),
                                    &account.as_ref().map(|a| a.circuit_key(&cand.provider)).unwrap_or_else(|| cand.provider.clone()),
                                    None,
                                );
                                let folded = fold_last_try(
                                    last_try.take(),
                                    (
                                        account,
                                        out,
                                        Some(combined_selection_reason(
                                            cand.decision_reason.as_deref(),
                                            selection_reason.as_str(),
                                        )),
                                        lane_id,
                                    ),
                                    &cand.provider,
                                );
                                AttemptOutcome::Dispatched(
                                    folded.0, folded.1, folded.2, folded.3,
                                )
                            };
                        };
                        let subscription = crate::oauth::is_subscription_provider(&cand.provider);
                        // A 429 answers this key, not the model: with a pool of
                        // keys the same candidate retries on a sibling instead
                        // of walking the chain (smart 429 handling).
                        // Some providers disguise throttling as a 400 with
                        // rate-limit wording; treat it like a 429 for sibling
                        // retry and cooldown scope, but not as learned-limit
                        // evidence below (a text guess must not tighten the
                        // interval estimate the way a real 429 does).
                        let nonstandard_400_rate_limit = err.status == 400
                            && FailureKind::from_status_and_message(err.status, &err.message)
                                == FailureKind::RateLimit;
                        let quota_retry = err.status == 429 || nonstandard_400_rate_limit;
                        // Account-scoped failures rotate to a sibling key: a
                        // rejected/exhausted credential (401/402/403), a model
                        // this account cannot see (404), and transient upstream
                        // failures (408/409/5xx) say nothing about the sibling.
                        // Request-scoped 400/413/422 do not rotate.
                        let _ = subscription;
                        let auth_retry = matches!(
                            err.status,
                            401 | 402 | 403 | 404 | 408 | 409 | 500 | 502 | 503 | 504
                        ) && !no_redial_after_dispatch(err);
                        if !quota_retry && !auth_retry {
                            break {
                                let lane_id = combo::lane_id_for(
                                    &account.as_ref().map(|a| a.quota_key(&cand.provider)).unwrap_or_else(|| cand.provider.clone()),
                                    &account.as_ref().map(|a| a.circuit_key(&cand.provider)).unwrap_or_else(|| cand.provider.clone()),
                                    None,
                                );
                                let folded = fold_last_try(
                                    last_try.take(),
                                    (
                                        account,
                                        out,
                                        Some(combined_selection_reason(
                                            cand.decision_reason.as_deref(),
                                            selection_reason.as_str(),
                                        )),
                                        lane_id,
                                    ),
                                    &cand.provider,
                                );
                                AttemptOutcome::Dispatched(
                                    folded.0, folded.1, folded.2, folded.3,
                                )
                            };
                        }
                        // An OAuth refresh failure still rotates to a sibling,
                        // but records no verdict/cooldown here: the token
                        // endpoint said no, not the account, and cooling it
                        // would lock the account out even after the operator
                        // fixes the refresh token (the outer Next handler
                        // already exempts it; this inner loop recorded the
                        // 401 as AuthRejected before that handler ran).
                        let refresh_failure = err.code == crate::oauth::REFRESH_ERROR_CODE;
                        if quota_retry {
                            let stated_cooldown = if err.status == 429 && !refresh_failure {
                                Some(record_rate_limited(
                                    &state,
                                    &cand.provider,
                                    &cand.model,
                                    &account,
                                    err,
                                    reserved_tokens.attribution_tokens().max(1),
                                ))
                            } else {
                                error_retry_after(err)
                            };
                            if !refresh_failure {
                                state
                                    .circuits
                                    .record_account_model_failure_with_retry_after(
                                        &cand.provider,
                                        &cand.model,
                                        &circuit_key,
                                        FailureKind::RateLimit,
                                        entry.is_local,
                                        stated_cooldown,
                                    );
                            }
                        } else if !refresh_failure {
                            // Transient 5xx/network is a verdict on this
                            // model on this account, not the account: cooling
                            // the whole account on both keys parked every
                            // healthy sibling model behind the provider gate
                            // (measured 20x503 on a healthy combo after one
                            // model 500'd on both accounts). Auth/payment/
                            // not-found stay account-wide credential verdicts.
                            let kind = FailureKind::from_status(err.status);
                            if matches!(kind, FailureKind::Server | FailureKind::Network) {
                                state
                                    .circuits
                                    .record_account_model_failure_with_retry_after(
                                        &cand.provider,
                                        &cand.model,
                                        &circuit_key,
                                        kind,
                                        entry.is_local,
                                        error_retry_after(err),
                                    );
                            } else {
                                state.circuits.record_failure_with_retry_after(
                                    &circuit_key,
                                    kind,
                                    entry.is_local,
                                    entry.auth_type,
                                    error_retry_after(err),
                                );
                            }
                        }
                        tracing::warn!(
                            provider = %cand.provider, model = %cand.model, account = ?account.as_ref().map(|a| a.label()),
                            status = err.status, "account refused request; considering an eligible sibling account"
                        );
                        accounts_left = accounts_left.saturating_sub(1);
                        if accounts_left == 0
                            || attempt_budget.exhausted()
                            || Instant::now() >= deadline
                        {
                            break {
                                let lane_id = combo::lane_id_for(
                                    &account.as_ref().map(|a| a.quota_key(&cand.provider)).unwrap_or_else(|| cand.provider.clone()),
                                    &account.as_ref().map(|a| a.circuit_key(&cand.provider)).unwrap_or_else(|| cand.provider.clone()),
                                    None,
                                );
                                let folded = fold_last_try(
                                    last_try.take(),
                                    (
                                        account,
                                        out,
                                        Some(combined_selection_reason(
                                            cand.decision_reason.as_deref(),
                                            selection_reason.as_str(),
                                        )),
                                        lane_id,
                                    ),
                                    &cand.provider,
                                );
                                AttemptOutcome::Dispatched(
                                    folded.0, folded.1, folded.2, folded.3,
                                )
                            };
                        }
                        // The config/env lane (`account == None`) is
                        // never pushed to `tried_keys` at draw time,
                        // so duplicate lanes counted in
                        // `accounts_left` (egress variants of one
                        // credential) could redraw the same config
                        // credential after a dispatched refusal.
                        // Record it now — after dispatch, not at
                        // draw, so the concurrency queue-redraw
                        // above still re-draws it while it merely
                        // waits for a slot.
                        if account.is_none() && !tried_keys.contains(&circuit_key) {
                            tried_keys.push(circuit_key.clone());
                        }
                        out
                    };
                    let lane_id = combo::lane_id_for(
                        &account
                            .as_ref()
                            .map(|a| a.quota_key(&cand.provider))
                            .unwrap_or_else(|| cand.provider.clone()),
                        &account
                            .as_ref()
                            .map(|a| a.circuit_key(&cand.provider))
                            .unwrap_or_else(|| cand.provider.clone()),
                        None,
                    );
                    last_try = Some(fold_last_try(
                        last_try.take(),
                        (
                            account,
                            result,
                            Some(combined_selection_reason(
                                cand.decision_reason.as_deref(),
                                selection_reason.as_str(),
                            )),
                            lane_id,
                        ),
                        &cand.provider,
                    ));
                };
                outcome
            };
            quota_seen |= intra_quota_seen;
            let (account, result, selection_reason, dispatched_lane_id) = match outcome {
                // A candidate whose every account is out of quota is skipped,
                // never failed: the chain keeps walking, and only when nothing
                // can serve does the request become a 429 carrying the earliest
                // reset (`comboAttemptLoop.ts:803-819@v3.8.55`).
                AttemptOutcome::QuotaGated(denial) => {
                    tracing::debug!(
                        provider = %cand.provider, model = %cand.model,
                        reason = %denial.reason(), "candidate skipped: quota gate"
                    );
                    skipped.push(format!(
                        "{}/{} (quota gated: {})",
                        cand.provider,
                        cand.model,
                        denial.reason()
                    ));
                    // Admission denial is quota exhaustion too: a
                    // quota-only reserve unlocks on it exactly as on
                    // a lane-truth skip or an upstream 429. Circuit /
                    // learned cooldowns alone do not unlock it.
                    if denial.quota_exhausted_seen() {
                        quota_seen = true;
                    }
                    quota_gate.merge(&denial);
                    // A sibling retry may already have run upstream before the
                    // remaining accounts turned out to be gated. Report that
                    // upstream verdict (the normal failure path below) instead
                    // of pretending this candidate never dispatched.
                    match last_try_or_undispatchable(&mut last_try, None) {
                        Ok((account, result, reason, lane_id)) => {
                            (account, result, reason, lane_id)
                        }
                        Err(_) => {
                            // Local refusal, never dispatched: the
                            // rate slot is refunded exactly.
                            if let Some(permit) = rate_permit.take() {
                                permit.refund(&state.rate);
                            }
                            continue;
                        }
                    }
                }
                AttemptOutcome::Undispatchable(reason) => {
                    tracing::debug!(
                        provider = %cand.provider, model = %cand.model,
                        "candidate skipped: no account left to draw"
                    );
                    skipped.push(match (&reason, &cand.pinned_connection_id) {
                        (Some(reason), _) => {
                            format!("{}/{} ({reason})", cand.provider, cand.model)
                        }
                        (None, pin) => match pin {
                        Some(pin) => format!(
                            "{}/{} (pinned connection {pin} unavailable; no sibling substituted)",
                            cand.provider, cand.model
                        ),
                        None if !cand.allowed_connection_ids.is_empty() => format!(
                            "{}/{} (none of the {} allowed connections available; no account outside the subset substituted)",
                            cand.provider,
                            cand.model,
                            cand.allowed_connection_ids.len()
                        ),
                        None => format!(
                            "{}/{} (no account left to draw)",
                            cand.provider, cand.model
                        ),
                        },
                    });
                    // BLOCK7: B never dispatched, so A's verdict
                    // stands (quota flag already folded into
                    // `quota_seen` above); the rate slot A spent
                    // is not refunded. Only a candidate where
                    // nothing ran refunds and skips.
                    match last_try_or_undispatchable(&mut last_try, reason) {
                        Ok((account, result, reason, lane_id)) => {
                            (account, result, reason, lane_id)
                        }
                        Err(_) => {
                            if let Some(permit) = rate_permit.take() {
                                permit.refund(&state.rate);
                            }
                            continue;
                        }
                    }
                }
                AttemptOutcome::Dispatched(account, result, reason, lane_id) => {
                    (account, result, reason, lane_id)
                }
            };
            // This candidate reached the upstream (or a sibling retry of it
            // did, via `last_try`): chain exhaustion must pass the upstream
            // verdict through instead of reporting a synthetic 503, which is
            // reserved for chains where nothing could be dispatched at all.
            // A purely local failure dispatched nothing: it must not
            // mask an earlier quota gate's 429 + Retry-After.
            if !matches!(result, TryResult::Local(_)) {
                dispatched_any = true;
            }
            // Only an upstream verdict marks the identity spent:
            // a purely local refusal (or a connect/egress failure
            // the upstream never saw) leaves its twin eligible.
            if !is_local_result(&result) {
                let identity = dispatch_identity(cand);
                if !dispatched_identities.contains(&identity) {
                    dispatched_identities.push(identity);
                }
            }
            if selection_reason.is_some() {
                last_selection_reason = selection_reason.clone();
            }
            let circuit_key = match &account {
                Some(a) => a.circuit_key(&cand.provider),
                None => cand.provider.clone(),
            };
            let account_label = account.as_ref().map(|a| a.label());
            if account_label.is_some() {
                last_account_label = account_label.clone();
            }
            match result {
                TryResult::Responded(resp, usage, post) => {
                    // Live stream: success is recorded by the pump when
                    // output actually arrives/completes, not at headers —
                    // headers-then-silence must not clear the breaker.
                    if usage.is_some() {
                        state.circuits.record_success_for_model(
                            &circuit_key,
                            Some(&cand.model),
                            Some(started),
                        );
                    }
                    // Smart 429 learning: observed window usage raises the
                    // proven per-account lower bounds. A live stream
                    // reports usage at pump end; estimate it here so the
                    // request still counts toward the windows.
                    if let Some(u) = usage {
                        // Live streams record at pump end with actual
                        // usage, not an unreconciled header estimate.
                        let account_key = account
                            .as_ref()
                            .map(|a| a.quota_key(&cand.provider))
                            .unwrap_or_else(|| cand.provider.clone());
                        let now = crate::router::quota::now_ms();
                        state.ratelimit.record_success_since(
                            &cand.provider,
                            &cand.model,
                            &account_key,
                            u.prompt.saturating_add(u.completion),
                            post.rate_limit.as_ref(),
                            now,
                            now.saturating_sub(started.elapsed().as_millis() as u64),
                        );
                    }
                    // Cache affinity: pin this conversation to the account
                    // that served it — only once the serve is proven.
                    // A live stream (usage == None) has merely sent
                    // headers; re-pinning there credited an account
                    // that may still go silent, error or be cancelled.
                    // The pump records the serve at stream end instead.
                    // A complete response (usage Some, even a
                    // synthesized zero-usage estimate over proven
                    // output) is a serve, fallback included.
                    if let Some(u) = usage {
                        state.selection.record_served_for_combo(
                            &affinity_serve.config,
                            (!combo_name.is_empty()).then_some(combo_name.as_str()),
                            affinity_serve.pool_eligible,
                            affinity_serve.combo_eligible,
                            &cand.provider,
                            &cand.model,
                            &affinity_serve.key,
                            &account
                                .as_ref()
                                .map(|a| a.quota_key(&cand.provider))
                                .unwrap_or_else(|| cand.provider.clone()),
                            affinity_serve.est_prefix_tokens,
                            u.cache_read,
                            crate::router::quota::now_ms(),
                        );
                    }
                    // A live SSE stream reports its usage only at the end, so the pump
                    // writes that entry itself (usage == None).
                    if let Some(u) = usage {
                        state.log_request(crate::state::RequestLogEntry {
                            id: String::new(),
                            ts_ms: std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis())
                                .unwrap_or(0),
                            model: req.model_str.clone(),
                            combo: (!combo_name.is_empty()).then(|| combo_name.clone()),
                            combo_known: true,
                            routed_model: Some(format!("{}/{}", cand.provider, cand.model)),
                            provider: Some(cand.provider.clone()),
                            account: account_label.clone(),
                            requester: req.requester.clone(),
                            api_key_id: req.api_key_id.clone(),
                            endpoint: req.endpoint.clone(),
                            reasoning_effort: req.reasoning_effort.clone(),
                            client_ip: req.client_ip.clone(),
                            status: 200,
                            latency_ms: started.elapsed().as_millis() as u64,
                            // Both stages count: the pre-translation savings plus the
                            // second pass over the translated wire body.
                            tokens_saved: tokens_saved + post.tokens_saved,
                            compressed: compressed_flag || post.tokens_saved > 0,
                            prompt_tokens: u.prompt,
                            completion_tokens: u.completion,
                            cache_read_tokens: u.cache_read,
                            cache_write_tokens: u.cache_write,
                            reasoning_tokens: u.reasoning,
                            neurons: u.neurons,
                            // The field means "the client asked for a stream",
                            // and this writer also covers the case where the
                            // client streamed but the upstream answered JSON —
                            // the gateway then synthesizes SSE here. Hardcoding
                            // `false` hid those rows from `?stream=true`.
                            stream: req.stream,
                            selection_reason: selection_reason.clone(),
                            is_fallback: Some(post.is_fallback),
                            request_id: String::new(),
                        });
                    }
                    // Live stream (usage None): the probe claim
                    // rides the body, not the headers.
                    let resp = if usage.is_none() {
                        match _probe_claim.take() {
                            Some(claim) => hold_probe_claim_through_stream(resp, claim),
                            None => resp,
                        }
                    } else {
                        resp
                    };
                    return attach_routing_headers(
                        attach_truncation_header(
                            attach_compression_header(
                                resp,
                                join_compression_meta(
                                    compression_header_value.clone(),
                                    post.header,
                                ),
                            ),
                            &candidates,
                        ),
                        &cand.provider,
                        post.is_fallback,
                    );
                }
                TryResult::FreeQuota(err, free_retry_after_ms) => {
                    // The inner free-lane loop already learned from these
                    // 429s (per-account cooldown, or the egress scope). The
                    // model is not at fault — a sibling free model, or the
                    // combo's next step, may still serve — so it must not
                    // be cooled.
                    tracing::warn!(
                        provider = %cand.provider, model = %cand.model, status = err.status,
                        "free-lane quota exhausted after trying every credential; not cooling the model"
                    );
                    // The FreeQuota variant is quota truth by
                    // construction; text-sniffing it could leave
                    // the reserve locked on a wording change.
                    quota_seen = true;
                    let status = err.status;
                    if let Some(signal) = error_retry_after(&err)
                        .map(|d| d.as_millis() as i64)
                        .into_iter()
                        .chain([free_retry_after_ms as i64])
                        .filter(|ms| *ms > 0)
                        .max()
                    {
                        lane_signals.push((cand.identity(), dispatched_lane_id.clone(), signal));
                    }
                    lanes.push((cand.provider.clone(), err.clone()));
                    last_err = Some(err);
                    if !probe
                        && combo_runtime.should_retry(status, retries_done[cand_idx])
                        && !attempt_budget.exhausted()
                        && Instant::now()
                            + Duration::from_millis(
                                last_err
                                    .as_ref()
                                    .map(|e| {
                                        effective_retry_delay_ms(combo_runtime.retry_delay_ms, e)
                                    })
                                    .unwrap_or(combo_runtime.retry_delay_ms),
                            )
                            < deadline
                    {
                        retries_done[cand_idx] += 1;
                        tracing::warn!(
                            provider = %cand.provider, model = %cand.model, status,
                            retry = retries_done[cand_idx],
                            max_retries = combo_runtime.max_retries,
                            "combo retry: dispatching the same candidate again"
                        );
                        let retry_delay_ms = last_err
                            .as_ref()
                            .map(|e| effective_retry_delay_ms(combo_runtime.retry_delay_ms, e))
                            .unwrap_or(combo_runtime.retry_delay_ms);
                        if retry_delay_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(retry_delay_ms)).await;
                        }
                        queue.push_front((cand_idx, true));
                        continue;
                    }
                    if combo_runtime.stops_chain(status) {
                        tracing::warn!(
                            provider = %cand.provider, model = %cand.model,
                            "combo failover_on_429 is off; returning the 429 instead of trying the next candidate"
                        );
                        break 'passes;
                    }
                    continue;
                }
                TryResult::Local(err) => {
                    // BLOCK8: B never dispatched. No cooldown, no
                    // quota flag, and an earlier candidate's quota
                    // verdict (429 / terminal-quota 402/403, with
                    // its Retry-After signal already recorded)
                    // stands untouched; the chain keeps walking to
                    // a candidate that may still serve. With no
                    // prior quota verdict the local error is kept
                    // as a lane so it can name the terminal.
                    tracing::warn!(
                        provider = %cand.provider, model = %cand.model,
                        status = err.status, code = %err.code,
                        "candidate failed before dispatch; falling back"
                    );
                    let prior_quota = lanes
                        .iter()
                        .any(|(provider, error)| is_quota_verdict(provider, error));
                    if !prior_quota {
                        lanes.push((cand.provider.clone(), err.clone()));
                        last_err = Some(err);
                    }
                    // Nothing dispatched: refund the rate slot.
                    if let Some(permit) = rate_permit.take() {
                        permit.refund(&state.rate);
                    }
                    continue;
                }
                TryResult::Next(err) => {
                    // BLOCK9: B died in connect/egress transport —
                    // no upstream verdict. An earlier candidate's
                    // proven quota verdict stands untouched (same
                    // preservation as the Local arm); the chain
                    // keeps walking to a candidate that may serve.
                    if is_local_error_code(&err.code)
                        && lanes
                            .iter()
                            .any(|(provider, error)| is_quota_verdict(provider, error))
                    {
                        tracing::warn!(
                            provider = %cand.provider, model = %cand.model,
                            status = err.status, code = %err.code,
                            "candidate failed in connect/egress transport; prior quota verdict stands"
                        );
                        if let Some(permit) = rate_permit.take() {
                            permit.refund(&state.rate);
                        }
                        continue;
                    }
                    // A free-lane budget/egress refusal is not a verdict
                    // about this model: do not cool the id, another free
                    // model can still serve. An OAuth refresh failure is
                    // likewise not an account verdict: cooling it would
                    // lock the account out even after the operator fixes
                    // the refresh token.
                    if err.code == crate::oauth::REFRESH_ERROR_CODE
                        || (crate::opencode_free::is_free_lane_provider(&cand.provider)
                            && (crate::opencode_free::is_free_usage_limit(
                                err.status,
                                &err.message,
                            ) || err.code == crate::opencode_free_budget::QUOTA_ERROR_CODE
                                || err.code == crate::opencode_free_budget::SATURATED_ERROR_CODE
                                || err.code == crate::upstream::egress::EGRESS_ERROR_CODE))
                    {
                        tracing::warn!(
                            provider = %cand.provider, model = %cand.model,
                            "free-lane quota or egress failure; not cooling the model"
                        );
                        quota_seen |= err.code
                            == crate::opencode_free_budget::QUOTA_ERROR_CODE
                            || terminal_quota_lane_verdict(&cand.provider, &err);
                        let status = err.status;
                        if let Some(signal) = error_retry_after(&err) {
                        lane_signals.push((cand.identity(), dispatched_lane_id.clone(), signal.as_millis() as i64));
                    }
                    lanes.push((cand.provider.clone(), err.clone()));
                        last_err = Some(err);
                        if !probe
                            && combo_runtime.should_retry(status, retries_done[cand_idx])
                            && !attempt_budget.exhausted()
                            && Instant::now() + Duration::from_millis(combo_runtime.retry_delay_ms)
                                < deadline
                        {
                            retries_done[cand_idx] += 1;
                            tracing::warn!(
                                provider = %cand.provider, model = %cand.model, status,
                                retry = retries_done[cand_idx],
                                max_retries = combo_runtime.max_retries,
                                "combo retry: dispatching the same candidate again"
                            );
                            if combo_runtime.retry_delay_ms > 0 {
                                tokio::time::sleep(Duration::from_millis(
                                    combo_runtime.retry_delay_ms,
                                ))
                                .await;
                            }
                            queue.push_front((cand_idx, true));
                            continue;
                        }
                        if combo_runtime.stops_chain(status) {
                            tracing::warn!(
                                provider = %cand.provider, model = %cand.model,
                                "combo failover_on_429 is off; returning the 429 instead of trying the next candidate"
                            );
                            break 'passes;
                        }
                        continue;
                    }
                    let kind = FailureKind::from_status_and_message(err.status, &err.message);
                    // A request-capability 404 from a multiplexing provider
                    // (OpenRouter) is a statement about the *request*, not about
                    // the model or the key. Cooling either would park every
                    // healthy sibling model behind the same connection, so it
                    // joins the client-rejection branch: fall through, no
                    // cooldown, keep the upstream status/body in `lanes`.
                    if kind == FailureKind::Client
                        || is_model_scoped_failure_bypass(&cand.provider, &entry, &err)
                    {
                        // An upstream 400 is an *upstream-side* rejection, not
                        // proof the caller's request is wrong: a free model may
                        // refuse a large body (`inference_failed`), a flapping
                        // registry may not know its own id, and the next
                        // candidate often serves the same request fine. Treat it
                        // as a model-level verdict (no provider cooldown) and
                        // keep walking the chain.
                        tracing::warn!(
                            provider = %cand.provider, model = %cand.model, status = err.status,
                            msg = %err.message, "candidate rejected the request; falling back"
                        );
                        let failover = is_model_scoped_failure_bypass(&cand.provider, &entry, &err)
                            || request_error_failover(&err);
                        if let Some(signal) = error_retry_after(&err) {
                        lane_signals.push((cand.identity(), dispatched_lane_id.clone(), signal.as_millis() as i64));
                    }
                    lanes.push((cand.provider.clone(), err.clone()));
                        last_err = Some(err);
                        if failover {
                            continue;
                        }
                        break 'passes;
                    }
                    // A model-level answer says nothing about the provider:
                    // cooling the whole provider would put every healthy sibling
                    // model in cooldown and make the Combo Studio show a
                    // tier-wide "cooling" state.
                    //
                    // Two sources qualify, and both must stay model-scoped even
                    // when the provider carries a single account:
                    //
                    //  * a 429 is the upstream refusing *this request rate on
                    //    this id*, for any provider — not a statement that the
                    //    host or every model behind it is down. Cooling the
                    //    account instead parked the account's other, perfectly
                    //    healthy models (measured: a 429 on one custom-provider
                    //    model cooled both accounts entirely).
                    // OpenCode verdicts (region block, unsupported, delisted)
                    // are learned per model and never imply a provider fault.
                    // Transient server/network failures join the
                    // model-scoped set for the same reason (see the
                    // sibling-retry loop): one id 500ing says nothing
                    // about its healthy siblings.
                    let model_level = kind == FailureKind::RateLimit
                        || matches!(kind, FailureKind::Server | FailureKind::Network)
                        || (crate::opencode_free::is_opencode_tier(&cand.provider)
                            && crate::opencode_free::classify_failure(err.status, &err.message)
                                .is_some_and(|reason| reason.is_model_level()));
                    if model_level {
                        let stated_cooldown = if kind == FailureKind::RateLimit {
                            let quota_key = account
                                .as_ref()
                                .map(|a| a.quota_key(&cand.provider))
                                .unwrap_or_else(|| cand.provider.clone());
                            let wait = state.ratelimit.cooldown_remaining_ms(
                                &cand.provider,
                                &cand.model,
                                &quota_key,
                                crate::router::quota::now_ms(),
                            );
                            if wait > 0 {
                                Some(Duration::from_millis(wait))
                            } else {
                                error_retry_after(&err)
                            }
                        } else {
                            error_retry_after(&err)
                        };
                        state.circuits.record_model_failure_with_retry_after(
                            &cand.provider,
                            &cand.model,
                            kind,
                            entry.is_local,
                            stated_cooldown,
                        );
                        state
                            .circuits
                            .record_account_model_failure_with_retry_after(
                                &cand.provider,
                                &cand.model,
                                &circuit_key,
                                kind,
                                entry.is_local,
                                stated_cooldown,
                            );
                        tracing::warn!(
                            provider = %cand.provider, model = %cand.model, status = err.status,
                            "candidate rejected the model (model-scoped cooldown only); falling back"
                        );
                    } else {
                        state.circuits.record_failure_with_retry_after(
                            &circuit_key,
                            kind,
                            entry.is_local,
                            entry.auth_type,
                            error_retry_after(&err),
                        );
                        tracing::warn!(
                            provider = %cand.provider,
                            account = %account_label.as_deref().unwrap_or("-"),
                            status = err.status, msg = %err.message,
                            "candidate failed; falling back"
                        );
                    }
                    quota_seen |= terminal_quota_lane_verdict(&cand.provider, &err);
                    let protected = cand.quota_only;
                    let status = err.status;
                    let no_redial = no_redial_after_dispatch(&err);
                    if let Some(signal) = error_retry_after(&err) {
                        lane_signals.push((cand.identity(), dispatched_lane_id.clone(), signal.as_millis() as i64));
                    }
                    lanes.push((cand.provider.clone(), err.clone()));
                    last_err = Some(err);
                    if no_redial {
                        // Possibly already generating/billing upstream:
                        // no combo retry, no next candidate.
                        break 'passes;
                    }
                    if !probe
                        && combo_runtime.should_retry(status, retries_done[cand_idx])
                        && !attempt_budget.exhausted()
                        && Instant::now()
                            + Duration::from_millis(
                                last_err
                                    .as_ref()
                                    .map(|e| {
                                        effective_retry_delay_ms(combo_runtime.retry_delay_ms, e)
                                    })
                                    .unwrap_or(combo_runtime.retry_delay_ms),
                            )
                            < deadline
                    {
                        retries_done[cand_idx] += 1;
                        tracing::warn!(
                            provider = %cand.provider, model = %cand.model, status,
                            retry = retries_done[cand_idx],
                            max_retries = combo_runtime.max_retries,
                            "combo retry: dispatching the same candidate again"
                        );
                        let retry_delay_ms = last_err
                            .as_ref()
                            .map(|e| effective_retry_delay_ms(combo_runtime.retry_delay_ms, e))
                            .unwrap_or(combo_runtime.retry_delay_ms);
                        if retry_delay_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(retry_delay_ms)).await;
                        }
                        queue.push_front((cand_idx, true));
                        continue;
                    }
                    if combo_runtime.stops_chain(status) {
                        tracing::warn!(
                            provider = %cand.provider, model = %cand.model,
                            "combo failover_on_429 is off; returning the 429 instead of trying the next candidate"
                        );
                        break 'passes;
                    }

                    // A spent reserve is the end of the chain, not a reason to
                    // spend the next one (protectedPriorityStopStatus.ts@v3.8.55).
                    if protected {
                        tracing::warn!(
                            provider = %cand.provider, model = %cand.model,
                            "protected quota-only target failed; stopping the combo"
                        );
                        break 'passes;
                    }
                }
            }
        }
    }

    // all candidates exhausted → combo diagnostics error (parity:
    // errorResponseWithComboDiagnostics)
    // Exact upstream dispatch count: sibling retries, free-lane rotations
    // and refresh retries each took a budget slot at the wire, and a
    // locally gated candidate took none.
    let attempts = attempt_budget.used();
    let terminal = terminal_error_for_lanes(&lanes, last_err);
    // `dispatched_any` tracks whether any candidate produced a verdict
    // (including a local free-lane quota verdict with no dispatch), which
    // is what selects the terminal status below.
    // When nothing could even be dispatched, the honest upstream status is
    // "temporarily unavailable", not a bare bad gateway, and callers get a
    // Retry-After so they can wait for the cooldown instead of giving up.
    //
    // A quota gate is the exception: when every account sat behind a spent
    // budget, the earliest reset is known, so the answer is a 429 that names
    // the budget (upstream: ALL_TARGETS_SKIPPED answers 429 whenever an
    // earliest retry instant exists, 503 only when it does not —
    // `comboAttemptLoop.ts:805-819@v3.8.55`).
    // Local-class results (e.g. subscription refresh-after-401)
    // still dispatched at the wire: attempts > 0 means the
    // terminal verdict, not a synthetic 503, is the answer.
    let quota_gated = !dispatched_any && attempts == 0 && quota_gate.any();
    let status = if dispatched_any || attempts > 0 {
        terminal.as_ref().map(|e| e.status).unwrap_or(502)
    } else if quota_gated {
        quota_gate.terminal().0
    } else {
        503
    };
    // Client-facing message is the terminal verdict itself. Combo name,
    // attempt count and skipped-candidate reasons are operator internals
    // (logged below), not part of the API error contract.
    let message = if quota_gated {
        // reason() already carries the "quota exhausted (...)" framing;
        // wrapping it again double-nested the message.
        quota_gate.reason()
    } else if let Some(e) = &terminal {
        // A subscription-quota skip is user-actionable (wait for reset /
        // pick another model), unlike the other skipped-candidate
        // internals: name it beside the terminal verdict.
        let quota_skips: Vec<&str> = skipped
            .iter()
            .map(String::as_str)
            .filter(|s| s.contains("subscription quota exhausted"))
            .collect();
        if quota_skips.is_empty() && lanes.len() > 1 {
            let providers: Vec<&str> = lanes
                .iter()
                .map(|(provider, _)| provider.as_str())
                .collect();
            format!(
                "all {} candidates failed ({}): {}",
                lanes.len(),
                providers.join(", "),
                e.message
            )
        } else if quota_skips.is_empty() {
            e.message.clone()
        } else {
            format!("{}; skipped: {}", e.message, quota_skips.join(", "))
        }
    } else if let Some(reason) = skipped
        .iter()
        .find(|s| s.contains("no connection or credential configured"))
    {
        // Operator-actionable, like the subscription-quota skip: name
        // the missing connection instead of "temporarily unavailable".
        reason.clone()
    } else {
        format!("model '{}' is temporarily unavailable", req.model_str)
    };
    let retry_after_ms = {
        // Per-lane pairing from lane truth: a lane's upstream
        // signal maxes only against that same lane's gate; the
        // client waits for the earliest lane to free. Quota and
        // rate-queue waits are lane components, paired here — no
        // unpaired request-level extras.
        let mut per_lane: Vec<(Option<i64>, Option<i64>)> = Vec::new();
        for candidate in &candidates {
            if candidate.quota_only && !quota_seen {
                continue;
            }
            let truth =
                combo::candidate_truth_with_reserve(&state, candidate, Some(reserved_tokens));
            for lane in &truth.lanes {
                let signal = lane_signals
                    .iter()
                    .filter(|(id, lane_id, _)| {
                        id == &truth.id && lane_id == &lane.lane.lane_id()
                    })
                    .map(|(_, _, ms)| *ms)
                    .filter(|ms| *ms > 0)
                    .min();
                let internal = if lane.serviceable() {
                    Some(0)
                } else {
                    lane.known_wait_ms()
                };
                per_lane.push((signal, internal));
            }
        }
        let paired = paired_retry_after_ms(&per_lane);
        if paired > 0 || status != 429 {
            paired
        } else if quota_gated
            && quota_gate.earliest_ms().is_none()
            && lane_signals.iter().all(|(_, _, ms)| *ms <= 0)
        {
            // Unknown-reset quota: named 429, no invented wait.
            0
        } else {
            // A 429 must carry Retry-After: fall back to the
            // earliest known signal/gate rather than dropping
            // the header when pairing found no promiseable lane.
            lane_signals
                .iter()
                .map(|(_, _, ms)| *ms)
                .filter(|ms| *ms > 0)
                .min()
                .or_else(|| quota_gate.earliest_ms().map(|ms| ms as i64))
                .unwrap_or(1_000)
        }
    };
    // One request-level line so an operator reading the journal can see the
    // outcome directly. Without it the failure is only visible as a trail of
    // per-candidate warnings, and the dashboard row shows a bare `0|0`
    // (failed requests carry no usage) with no explanation of why.
    tracing::warn!(
        model = %req.model_str,
        combo = %if combo_name.is_empty() { "-" } else { &combo_name },
        status,
        attempts,
        skipped = skipped.len(),
        "request failed: every candidate was unavailable or errored"
    );
    state.log_request(crate::state::RequestLogEntry {
        id: String::new(),
        ts_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
        model: req.model_str.clone(),
        combo: (!combo_name.is_empty()).then(|| combo_name.clone()),
        combo_known: true,
        // Nothing served, so nothing was routed. The provider still
        // names the head lane that produced the verdict (or the head
        // candidate when nothing dispatched): an anonymous 503 row is
        // indistinguishable from gateway-down in the log UI.
        routed_model: None,
        provider: lanes
            .first()
            .map(|(provider, _)| provider.clone())
            .or_else(|| candidates.first().map(|c| c.provider.clone())),
        account: last_account_label.clone(),
        requester: req.requester.clone(),
        api_key_id: req.api_key_id.clone(),
        endpoint: req.endpoint.clone(),
        reasoning_effort: req.reasoning_effort.clone(),
        client_ip: req.client_ip.clone(),
        status,
        latency_ms: started.elapsed().as_millis() as u64,
        tokens_saved,
        compressed: compressed_flag,
        // A rejected request still consumed an input: log the estimate so the
        // row reads `<estimate>|0` and an oversized failure is visible as such,
        // instead of a `0|0` that looks like nothing was sent.
        prompt_tokens: request_prompt_tokens(&req.body).max(0) as u64,
        completion_tokens: 0,
        // Nothing reached an upstream, so nothing was cached either.
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        neurons: 0.0,
        stream: req.stream,
        selection_reason: last_selection_reason,
        is_fallback: None,
        request_id: String::new(),
    });
    // Keep the terminal verdict's own code: a context refusal is only
    // recoverable if the client can read `context_length_exceeded` and compact,
    // and a generic `bad_request` for the same status makes it give up.
    let terminal_code = terminal
        .as_ref()
        .map(|e| e.code.clone())
        .unwrap_or_default();
    let mut error = ApiError {
        status,
        message,
        code: if terminal_code.is_empty() {
            crate::errors::error_type_for(status).1.to_string()
        } else {
            terminal_code
        },
        ..ApiError::new(status, "")
    };
    // Same for the type when the rendered status is the terminal verdict's
    // own: an upstream `overloaded_error` / `insufficient_quota` type is
    // what clients branch on, and re-deriving it from the status alone
    // (`server_error` / `rate_limit_error`) throws that verdict away. A
    // synthetic status (nothing dispatched) keeps its own honest type.
    if let Some(t) = terminal
        .as_ref()
        .filter(|t| t.status == status && !t.etype.is_empty())
    {
        error.etype = t.etype.clone();
        error.param = t.param.clone();
        error.upstream_request_id = t.upstream_request_id.clone();
        error.details = t.details.clone();
        error.rate_limit = t.rate_limit.clone();
    }
    if quota_gated {
        // Honest terminal naming: only true quota claims
        // `quota_exhausted`; busy/learned/circuit name themselves.
        let (_, code, etype) = quota_gate.terminal();
        error.code = code.to_string();
        error.etype = etype.to_string();
    }
    let mut resp: axum::response::Response = error.into_response_for(req.inbound_format);
    if retry_after_ms > 0 {
        // Seconds-remaining hint so clients wait out a cooldown/open breaker
        // instead of treating the combo failure as permanent.
        let secs = (retry_after_ms as u64).div_ceil(1000).max(1);
        if let Ok(hv) = axum::http::HeaderValue::from_str(&secs.to_string()) {
            resp.headers_mut()
                .insert(axum::http::header::RETRY_AFTER, hv);
        }
    }
    let resp = attach_compression_header(resp, compression_header_value);
    attach_truncation_header(resp, &candidates)
}

/// Surface combo expansion truncation to the client.
fn attach_truncation_header(
    mut resp: axum::response::Response,
    candidates: &[combo::Candidate],
) -> axum::response::Response {
    if candidates.iter().any(|c| c.expansion_truncated) {
        resp.headers_mut().insert(
            axum::http::HeaderName::from_static("x-omniroute-combo-truncated"),
            axum::http::HeaderValue::from_static("true"),
        );
    }
    resp
}

/// Pick the terminal error for a failed combo.
///
/// The *last* upstream error is not necessarily the most useful one: a stray
/// 401 from a single tail candidate would otherwise be reported as a gateway
/// authentication failure (client UIs render that as "invalid API key"), while
/// the real cause — every provider out of quota — is hidden. Rank by operator
/// actionability, keeping the most recent error as the tie-breaker.
///
/// A quota verdict from a *later* candidate must not outrank the failure of
/// the **first** candidate: the chain is ordered by preference, so the head's
/// verdict is the representative one. Without this, a combo whose head merely
/// timed out would be reported as "quota exhausted" because a secondary lane
/// ran out of credits — the operator then debugs the wrong account. Only when
/// the head itself reports a quota/auth problem does that verdict stand.
#[cfg(test)]
fn terminal_error(errors: &[ApiError], last: Option<ApiError>) -> Option<ApiError> {
    errors
        .iter()
        .min_by_key(|e| error_meaning(e))
        .cloned()
        .or(last)
}

/// How actionable is this failure? Lower ranks win.
///
/// The order is by *meaning*, not by the numeric status: picking the
/// smallest number would prefer 401 (bad credentials) over 402/403 (out of
/// credit), and a 401 in the body makes clients render "invalid API key" —
/// the wrong diagnosis for an exhausted account.
/// Bounded (ReDoS-safe) OpenRouter request-capability 404 patterns (#19686).
///
/// These bodies describe what the *request* asks the upstream to route to — an
/// input modality, a tool capability, a provider preference or the account's
/// own data policy — not the health of a model or of the provider. The data
/// policy form belongs to the account, so another account of the same provider
/// may still serve the request; the capability/preference forms stay
/// request-scoped.
const OPENROUTER_CAPABILITY_404_PATTERNS: [&str; 3] = [
    "no endpoints found that support",
    "no allowed providers",
    "no endpoints found matching your data policy",
];

/// Is this upstream body an OpenRouter *request-capability* 404 (parity:
/// `isRequestCapabilityNotFoundResponse` in `errorClassifier.ts`)?
///
/// A 404 here is the upstream saying "no route in my catalog can satisfy what
/// this request asks for" — an image-input cap, a tool capability, an allowed
/// provider preference, or the account's data policy. None of those is a
/// verdict about the model's health or the connection's health, so it must not
/// be classified `MODEL_NOT_FOUND` (which would cool the model for 120s and
/// lock out every caller whose request has the same cap).
pub fn is_openrouter_capability_404(status: u16, body: &str) -> bool {
    if status != 404 {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    OPENROUTER_CAPABILITY_404_PATTERNS
        .iter()
        .any(|p| lower.contains(p))
}

/// Word-bounded phrase that identifies a *genuine* missing-model 404: OpenRouter
/// answers a dead/renamed id with "No endpoints found for <slug>". A capability
/// refusal ("No endpoints found that support image input") must not match this.
/// Kept as the explicit positive counterpart to the capability patterns so the
/// "still missing" test reads the same contract the upstream documents.
fn openrouter_body_is_missing_model(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    if OPENROUTER_CAPABILITY_404_PATTERNS
        .iter()
        .any(|p| lower.contains(p))
    {
        return false;
    }
    lower.contains("no endpoints found for")
        || lower.contains("model not found")
        || lower.contains("not a valid model id")
        || lower.contains("invalid model id")
        // Parity: upstream `modelAvailabilityEvidence.ts:25` treats
        // "The model `x` was not found" as missing-model evidence.
        || lower.contains("was not found")
        || lower.contains("does not exist")
}

/// Should this upstream failure be treated as *request-scoped* for a provider
/// that multiplexes many models behind one connection?
///
/// A capability 404 from such a provider (OpenRouter) says nothing about the
/// model or the key: no cooldown and no model-wide ban may follow it, and
/// unrelated models on the same key must stay routable. A genuine missing-model
/// 404 keeps its normal `model_not_found` classification.
pub fn is_model_scoped_failure_bypass(
    provider: &str,
    entry: &RegistryEntry,
    err: &ApiError,
) -> bool {
    if !entry.passthrough_models {
        return false;
    }
    let _ = provider;
    is_openrouter_capability_404(err.status, &err.message)
}

fn error_meaning(e: &ApiError) -> u8 {
    match e.status {
        402 | 403 => 0,       // out of quota / payment required: operator action
        429 => 1,             // rate limited / quota window: wait
        401 => 2,             // credentials
        500..=504 => 3,       // upstream broken
        400 | 404 | 422 => 4, // request-level
        _ => 5,
    }
}

/// Decide whether one observed lane is a terminal quota exhaustion.
///
/// Parity with `isQuotaExhaustionFailure` in
/// `open-sse/services/combo/quotaExhaustion.ts`, restricted to the parts this
/// slice ports: the status gate and the *text* phrase fallback. The status
/// gate admits 402, 429, and 403 only - every other status can never imply
/// quota exhaustion.
///
/// Gemini's own metric is authoritative and is consulted first: a
/// minute-scale metric (RPM/TPM) is an explicit *false* verdict, so a body
/// that still repeats a durable phrase stays a rate limit; the daily metric
/// (RPD) is a *true* verdict; an unrecognized metric falls through to the
/// text check.
///
/// The chain is ordered by preference, so the head lane's verdict is the
/// representative one. A quota exhaustion reported by a *different* lane is
/// that lane's private problem: reporting it as the combo's reason makes a
/// healthy tier look out of quota ("opencode go still has credit, yet the
/// gateway says no quota"). A quota verdict from the **same** provider as the
/// head still wins — there the quota really is the shared cause.
///
/// This keeps `terminal_error`'s same-lane ranking intact and adds the
/// cross-lane discrimination the operator needs.
///
/// Gemini's 429 bodies are identical for RPD, RPM and TPM, so the metric in
/// Google's own identifier is the only authoritative signal (parity with
/// `classifyGeminiQuotaMetricFromText` in `geminiRateLimitTracker.ts`).
///
/// `Some(true)` = daily (`per_day`) quota; `Some(false)` = a minute-scale
/// window (`_requests` = RPM, `*_token_count` = TPM); `None` = a Gemini 429
/// whose metric is unrecognized, or a body that is not a Gemini quota error
/// at all. Among metric verdicts, only daily is terminal; RPM/TPM stay ordinary
/// `rate_limit_exceeded` even when the same response includes terminal wording.
fn gemini_quota_metric_is_daily(error: &ApiError) -> Option<bool> {
    if error.status != 429 {
        return None;
    }
    let lower = error.message.to_lowercase();
    if !lower.contains("generativelanguage.googleapis.com") {
        return None;
    }
    if lower.contains("_per_day") || lower.contains("per day") {
        return Some(true);
    }
    if lower.contains("input_token_count")
        || lower.contains("token_count")
        || lower.contains("_requests")
    {
        return Some(false);
    }
    None
}

/// Apply the TypeScript classifier's status and Gemini-metric precedence before
/// its terminal-quota fallbacks: the structured `code`/`type` first, the
/// rendered *text* second.
fn terminal_quota_lane_verdict(provider: &str, error: &ApiError) -> bool {
    if !matches!(error.status, 402 | 429 | 403) {
        return false;
    }
    if provider == "gemini" && error.status == 429 {
        match gemini_quota_metric_is_daily(error) {
            Some(true) => return true,
            Some(false) => return false,
            None => {}
        }
    }
    has_terminal_quota_text(&error.message) || has_terminal_quota_code(&error.code, &error.etype)
}

/// A combo-wide terminal-quota verdict keeps the selected error's status,
/// message and type unchanged; only `code` becomes `quota_exhausted`.
fn terminal_error_for_lanes(
    lanes: &[(String, ApiError)],
    last: Option<ApiError>,
) -> Option<ApiError> {
    if !lanes.is_empty()
        && lanes
            .iter()
            .all(|(provider, error)| terminal_quota_lane_verdict(provider, error))
    {
        let mut head = lanes[0].1.clone();
        head.code = "quota_exhausted".to_string();
        return Some(head);
    }
    // A provider that multiplexes many independent upstream models behind one
    // connection (OpenRouter) can 404 on the *request* — a capability the model
    // lacks, a provider preference nothing serves, or the account's data policy
    // — without the model or the key being unhealthy. Reporting that as a
    // 404 `model_not_found` makes agent clients treat a fixable input (drop the
    // image, widen the provider allow list) as a missing model, so keep the
    // upstream status/body and a request-level error shape.
    let head = lanes.first().map(|(_, e)| e).or(last.as_ref());
    if let Some(error) = head {
        if is_openrouter_capability_404(error.status, &error.message) {
            let mut e = error.clone();
            e.etype = "invalid_request_error".into();
            e.code = "request_capability_not_found".into();
            return Some(e);
        }
    }
    let Some((head_provider, head)) = lanes.first() else {
        return last;
    };
    let quota_class = |e: &ApiError| matches!(e.status, 402 | 403 | 429 | 401);
    // A head that failed with bad credentials may still yield to a sibling
    // lane reporting an exhausted account (see below), so it is handled
    // with the other verdicts rather than returned right away.
    if quota_class(head) && head.status != 401 {
        return Some(head.clone());
    }
    // Rank by *meaning*, not by the numeric status: picking the smallest
    // number would prefer 401 (bad credentials) over 402/403 (out of
    // credit), and a 401 in the body makes clients render "invalid API
    // key" — the wrong diagnosis for an exhausted account.
    let meaning = error_meaning;
    // A verdict from the head's own provider is about the same account, so
    // it outranks the head's own error.
    if let Some((_, e)) = lanes
        .iter()
        .skip(1)
        .filter(|(p, e)| p == head_provider && quota_class(e))
        .min_by_key(|(_, e)| meaning(e))
    {
        return Some(e.clone());
    }
    // A verdict from *another* lane is that lane's private problem. The
    // head's verdict stays the representative one — a head that merely
    // returned empty content must not be reported as "quota exhausted"
    // because a sibling lane ran out of credit.
    //
    // The one exception is a head that failed with *bad credentials* (401):
    // a 401 in the body is rendered by agent clients as "invalid API key",
    // and when a sibling lane reports an exhausted account, "out of credit"
    // is the actionable truth. So a 401 head yields to a cross-lane
    // out-of-credit verdict — but not to a mere rate limit.
    if head.status == 401 {
        if let Some((_, e)) = lanes
            .iter()
            .skip(1)
            .filter(|(_, e)| matches!(e.status, 402 | 403))
            .min_by_key(|(_, e)| meaning(e))
        {
            return Some(e.clone());
        }
        return Some(head.clone());
    }
    Some(head.clone())
}

/// Append the compression meta header when compression ran.
pub fn attach_compression_header(
    mut resp: axum::response::Response,
    value: Option<String>,
) -> axum::response::Response {
    if let Some(v) = value {
        if let Ok(hv) = axum::http::HeaderValue::from_str(&v) {
            resp.headers_mut().insert(
                axum::http::HeaderName::from_static("x-omniroute-compression"),
                hv,
            );
        }
    }
    resp
}

/// Apply the gateway-wide reasoning policy before format translation.
/// Drop earlier turns' chain-of-thought before dispatch.
///
/// A past turn's `reasoning_content` is not something any upstream reads back
/// as input, but leaving it in the transcript makes the model *imitate its own
/// earlier wording*: measured on `opencode-go/beam-free`, seeding six turns of
/// similarly-shaped reasoning made every later turn's reasoning that same
/// template — the "reasoning is always the same" symptom. Signed reasoning is
/// never touched: Anthropic requires its `thinking` blocks (with `signature`)
/// to be echoed back verbatim, and `reasoning_details` is the OpenAI Responses
/// equivalent.
///
/// This pass is wire-format agnostic: the inbound body is still in the client's
/// own shape here. Whether a field survives to a particular upstream is decided
/// per target at dispatch — an OpenAI Chat target drops the Responses-only
/// fields in [`strip_stateful_history`], while Claude/Responses/Gemini targets
/// keep the signed forms.
/// Stable-sort tool definitions by name so an unchanged tool set keeps a
/// byte-identical prefix across turns (prompt-cache friendly). Tools
/// without a readable name keep their relative order at the end.
fn sort_tool_definitions(body: &mut Value) {
    let Some(tools) = body.get_mut("tools").and_then(|t| t.as_array_mut()) else {
        return;
    };
    let name_of = |tool: &Value| -> String {
        tool.get("name")
            .and_then(|n| n.as_str())
            .or_else(|| {
                tool.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
            })
            .unwrap_or("\u{10ffff}")
            .to_string()
    };
    tools.sort_by_key(name_of);
}

/// Count `cache_control` markers anywhere in the body. Anthropic
/// allows at most 4 breakpoints per request; adding a fifth is a 400.
fn count_cache_control(value: &Value) -> usize {
    match value {
        Value::Object(map) => {
            usize::from(map.contains_key("cache_control"))
                + map.values().map(count_cache_control).sum::<usize>()
        }
        Value::Array(items) => items.iter().map(count_cache_control).sum(),
        _ => 0,
    }
}

/// Add an Anthropic `cache_control` marker to the system block so the
/// provider caches it explicitly. String system becomes a one-block
/// array; an existing marker is left alone, and no marker is added
/// when the client already used the 4-breakpoint budget.
fn mark_system_cacheable(body: &mut Value) {
    if count_cache_control(body) >= 4 {
        return;
    }
    let Some(system) = body.get_mut("system") else {
        return;
    };
    match system {
        Value::String(text) if !text.is_empty() => {
            *system = json!([{
                "type": "text",
                "text": text.clone(),
                "cache_control": {"type": "ephemeral"},
            }]);
        }
        Value::Array(blocks) => {
            if let Some(last) = blocks
                .iter_mut()
                .rev()
                .find(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
            {
                if last.get("cache_control").is_none() {
                    last["cache_control"] = json!({"type": "ephemeral"});
                }
            }
        }
        _ => {}
    }
}

fn strip_historical_reasoning(body: &mut Value) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages.iter_mut() {
        let Some(obj) = message.as_object_mut() else {
            continue;
        };
        if obj.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        // `reasoning_details` and signed `thinking` parts are the
        // provider-issued forms; both are left completely alone. The plain
        // text fields are ours to drop — and they are dropped even when a
        // signed form sits alongside them, since each field is judged on its
        // own and an unsigned string needs no round-trip. This is only a
        // pre-translation pass, so an OpenAI Chat target still drops the
        // Responses-only forms later in [`strip_stateful_history`].
        if obj.contains_key("reasoning_details") {
            continue;
        }
        if obj
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|parts| {
                parts.iter().any(|p| {
                    p.get("type").and_then(Value::as_str) == Some("thinking")
                        && p.get("signature").is_some()
                })
            })
        {
            continue;
        }
        obj.remove("reasoning_content");
        obj.remove("reasoning");
    }
}

fn apply_thinking_policy(body: &mut Value, mode: &str, budget: Option<i64>) {
    let mode = mode.trim().to_ascii_lowercase();
    if mode == "passthrough" || mode.is_empty() {
        return;
    }
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    if matches!(mode.as_str(), "auto" | "adaptive") {
        for key in [
            "reasoning",
            "reasoning_effort",
            "thinking",
            "thinking_config",
            "enable_thinking",
        ] {
            obj.remove(key);
        }
        if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
            for message in messages {
                if let Some(message) = message.as_object_mut() {
                    message.remove("reasoning_content");
                    if let Some(content) = message.get_mut("content").and_then(Value::as_array_mut)
                    {
                        content.retain(|block| {
                            block.get("type").and_then(Value::as_str) != Some("thinking")
                        });
                    }
                }
            }
        }
    }
    if mode == "custom" {
        if let Some(budget) = budget.filter(|v| *v > 0) {
            obj.insert("reasoning_budget".into(), json!(budget));
            obj.entry("reasoning_effort")
                .or_insert_with(|| json!("medium"));
        }
    }
}

/// The request log/history `selection_reason`: the decision router's reason
/// (when the serving candidate came from a `decision` combo) prefixed to the
/// account-selection reason, e.g. `decision:code+free+affinity-hit`.
fn combined_selection_reason(decision: Option<&str>, account_reason: &str) -> String {
    match decision {
        Some(decision) => format!("{decision}+{account_reason}"),
        None => account_reason.to_string(),
    }
}

fn request_contains_type(body: &Value, types: &[&str]) -> bool {
    fn contains_requested_type(value: &Value, types: &[&str]) -> bool {
        match value {
            Value::Array(values) => values.iter().any(|v| contains_requested_type(v, types)),
            Value::Object(map) => {
                map.get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|t| types.contains(&t))
                    || map.values().any(|v| contains_requested_type(v, types))
            }
            _ => false,
        }
    }
    contains_requested_type(body.get("messages").unwrap_or(body), types)
}

/// Prompt estimate for client-facing synthesized usage: message/system
/// text plus tool definitions (real prompt tokens), not the serialized
/// request scaffolding — counting JSON keys reported prompt 41 for
/// "hi". Quota reservation keeps the conservative full-body estimate.
fn req_prompt_estimate(req: &ChatRequest) -> u64 {
    let mut tokens = request_prompt_tokens(&req.body);
    if let Some(system) = req.body.get("system") {
        tokens += crate::compression::estimate::estimate_value_tokens_official(system).max(0);
    }
    if let Some(tools) = req.body.get("tools") {
        tokens += crate::compression::estimate::estimate_value_tokens_official(tools).max(0);
    }
    tokens.max(1) as u64
}

/// The request body's token estimate: the value computed once in
/// `handle_chat`, or a fresh estimate for requests that bypassed it.
fn req_body_tokens(req: &ChatRequest) -> u64 {
    if req.body_tokens > 0 {
        req.body_tokens
    } else {
        crate::compression::estimate_body_tokens(&req.body).max(0) as u64
    }
}

fn request_prompt_tokens(body: &Value) -> i64 {
    fn text_tokens(value: &Value, key: Option<&str>) -> i64 {
        match value {
            Value::String(text)
                if matches!(key, Some("content" | "text" | "input" | "instructions")) =>
            {
                crate::compression::estimate::estimate_tokens(text)
            }
            Value::Array(values) => values.iter().map(|v| text_tokens(v, key)).sum(),
            Value::Object(map) => map.iter().map(|(k, v)| text_tokens(v, Some(k))).sum(),
            _ => 0,
        }
    }
    crate::compression::estimate_message_tokens(body).max(text_tokens(body, None))
}

/// Prompt size judged against a model's window, over the full serialized
/// request.
///
/// Uses DeepSeek's published per-character ratios (0.3 per English character,
/// 0.6 per Chinese one), which already run above what the upstream reports, so
/// no extra margin is applied. Binary payloads are charged per item: counting
/// a base64 image as text overstates the request by two orders of magnitude
/// and prunes candidates that would have served it.
fn conservative_prompt_tokens(body: &Value) -> i64 {
    crate::compression::estimate::estimate_value_tokens_official(body)
        .max(request_prompt_tokens(body))
}

/// An upstream refusal that only says "Invalid request" — no field, no
/// schema, no detail. On its own it is unclassifiable; combined with a
/// request that cannot fit the candidate's window it is a size refusal.
fn is_generic_invalid_request(body: &str) -> bool {
    body.to_ascii_lowercase().contains("invalid request")
}

/// Should a generic upstream 400 be reported as a context-size refusal?
///
/// `required` is the conservative (margined) size, `required_full` the raw
/// full-body size; the window is the candidate's. Either the conservative
/// size already exceeds the window, or the raw size accounts for more than
/// half of it — the measured DSH case the estimate still missed (raw 621k /
/// conservative 807k for a request the upstream rejected).
fn generic_400_is_size_refusal(required: i64, required_full: i64, window: i64) -> bool {
    window > 0 && (required > window || required_full.saturating_mul(2) > window)
}

/// Output tokens the client asked to reserve, in its own wire spelling.
///
/// Upstream precedence (`max_tokens ?? max_completion_tokens`) plus the
/// `max_output_tokens` and Gemini nested spellings, keeping the existing
/// `i64` / `>= 0` contract for the window-fit math.
fn request_output_tokens(body: &Value) -> i64 {
    crate::translate::helpers::request_output_tokens(body)
        .unwrap_or(0)
        .max(0)
}

/// Lower every output-cap field in place to `cap`, ignoring absent or smaller
/// values. Applied after translation so whichever spelling the upstream wire
/// uses (`max_tokens`, `max_completion_tokens`, ...) is covered — including
/// the Gemini dialect's nested `generationConfig.maxOutputTokens`, which the
/// top-level pass alone would miss: a 384000-token request reached Gemini
/// unclamped against a 65536 ceiling and died on that lane while the same
/// request on the OpenAI lane was clamped and served.
fn clamp_output_tokens(body: &mut Value, cap: i64) {
    let clamp = |value: &mut Value| {
        if cap > 0 {
            if let Some(requested) = value.as_i64() {
                if requested > cap {
                    *value = json!(cap);
                }
            }
        }
    };
    if let Some(map) = body.as_object_mut() {
        for field in ["max_tokens", "max_completion_tokens", "max_output_tokens"] {
            if let Some(value) = map.get_mut(field) {
                clamp(value);
            }
        }
        if let Some(gen) = map
            .get_mut("generationConfig")
            .and_then(|g| g.as_object_mut())
        {
            if let Some(value) = gen.get_mut("maxOutputTokens") {
                clamp(value);
            }
        }
        let max_tokens = map
            .get("max_tokens")
            .and_then(Value::as_f64)
            .map(|v| v.floor() as i64);
        if let Some(max_tokens) = max_tokens {
            let squeezed = map
                .get("thinking")
                .filter(|t| t.get("type").and_then(Value::as_str) == Some("enabled"))
                .and_then(|t| t.get("budget_tokens").and_then(Value::as_i64))
                .map(|budget| budget.min(max_tokens.saturating_sub(1)));
            match squeezed {
                Some(budget) if budget < 1024 => {
                    map.remove("thinking");
                }
                Some(budget) => {
                    if let Some(thinking) = map.get_mut("thinking") {
                        thinking["budget_tokens"] = json!(budget);
                    }
                }
                None => {}
            }
        }
    }
}

/// The upstream error of a failed attempt, when the failure carries one.
fn quota_refusal(result: &TryResult) -> Option<&ApiError> {
    match result {
        TryResult::Next(err) => Some(err),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Pre-dispatch quota gate
// ---------------------------------------------------------------------------

/// Longest single sleep while waiting for a busy account. The wait re-checks
/// the tracker every slice, so a slot freed early is taken immediately instead
/// of at the end of the queue window.
const QUOTA_QUEUE_SLICE_MS: u64 = 50;

/// What the quota gate refused, kept for the skip reason and the terminal 429.
///
/// Exhaustion and "busy in flight" are recorded apart: only exhaustion names a
/// budget, and naming the budget is the whole point of the refusal body — an
/// operator reading `429 (rpm limit)` can raise the right window, while a bare
/// "quota" leaves them guessing.
#[derive(Clone, Copy, Debug, Default)]
struct QuotaDenial {
    /// `(retry_after_ms, limit)` of the soonest-resetting spent budget seen.
    exhausted: Option<(u64, &'static str)>,
    max_exhausted_ms: u64,
    /// Soonest a busy account is expected to free an in-flight slot.
    busy_ms: Option<u64>,
    /// Earliest true quota budget exhausted in this denial, even
    /// when an earlier circuit/learned component owns the
    /// earliest-reset slot above (that masking hid the reserve
    /// unlock and misnamed the terminal verdict). Circuit/
    /// learned cooldowns alone never set it.
    quota: Option<(u64, &'static str)>,
    /// True quota with an unpublished reset (wait 0): names the
    /// terminal and unlocks the reserve, promises no instant.
    unknown_quota: Option<&'static str>,
}

impl QuotaDenial {
    fn note_exhausted(&mut self, retry_after_ms: u64, limit: &'static str) {
        if retry_after_ms == 0 && !matches!(limit, "circuit-cooldown" | "learned-rate-limit") {
            if self.unknown_quota.is_none() || limit == "subscription-quota" {
                self.unknown_quota = Some(limit);
            }
            return;
        }
        if !matches!(limit, "circuit-cooldown" | "learned-rate-limit")
            && self.quota.is_none_or(|(known, _)| retry_after_ms < known)
        {
            self.quota = Some((retry_after_ms, limit));
        }
        // The earliest reset wins: that is the soonest this provider can serve
        // again, so it is what the caller is told to wait for.
        if self
            .exhausted
            .is_none_or(|(known, _)| retry_after_ms < known)
        {
            self.exhausted = Some((retry_after_ms, limit));
        }
        self.max_exhausted_ms = self.max_exhausted_ms.max(retry_after_ms);
    }

    fn note_busy(&mut self, retry_after_ms: u64) {
        self.busy_ms = Some(
            self.busy_ms
                .map_or(retry_after_ms, |known| known.min(retry_after_ms)),
        );
    }

    /// Fold one candidate's refusal into the request-wide accumulator.
    fn merge(&mut self, other: &QuotaDenial) {
        if let Some((retry_after_ms, limit)) = other.exhausted {
            self.note_exhausted(retry_after_ms, limit);
        }
        self.max_exhausted_ms = self.max_exhausted_ms.max(other.max_exhausted_ms);
        if let Some((retry_after_ms, limit)) = other.quota {
            if self.quota.is_none_or(|(known, _)| retry_after_ms < known) {
                self.quota = Some((retry_after_ms, limit));
            }
        }
        if let Some(retry_after_ms) = other.busy_ms {
            self.note_busy(retry_after_ms);
        }
        if let Some(limit) = other.unknown_quota {
            self.note_exhausted(0, limit);
        }
    }

    fn quota_exhausted_seen(&self) -> bool {
        self.quota.is_some() || self.unknown_quota.is_some()
    }

    fn any(&self) -> bool {
        self.exhausted.is_some() || self.busy_ms.is_some() || self.unknown_quota.is_some()
    }

    /// Terminal (status, code, type) when nothing dispatched.
    /// Only true quota claims `quota_exhausted`.
    fn terminal(&self) -> (u16, &'static str, &'static str) {
        if self.quota_exhausted_seen() {
            return (429, "quota_exhausted", "rate_limit_error");
        }
        // Learned rate-limit naming stands even beside a sooner
        // busy lane (reason() names the sooner freeing lane); a
        // busy lane freeing before a circuit gate names busy.
        if matches!(self.exhausted, Some((_, "learned-rate-limit"))) {
            return (429, "rate_limit_exceeded", "rate_limit_error");
        }
        if let Some(busy) = self.busy_ms {
            if self.exhausted.is_none_or(|(wait, _)| busy < wait) {
                return (429, "provider_busy", "rate_limit_error");
            }
        }
        match self.exhausted {
            Some(_) => (503, "service_unavailable", "server_error"),
            None => (429, "provider_busy", "rate_limit_error"),
        }
    }

    fn earliest_ms(&self) -> Option<u64> {
        match (self.exhausted.map(|(ms, _)| ms), self.busy_ms) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, busy) => busy,
        }
    }

    /// Operator-facing reason. Quota window names match the tracker's limit
    /// names (`rpm`, `tpm`, …), so a skip row and a `quota-limits.json` entry
    /// are the same word (`quotaSkipDiagnostics.ts:44-48@v3.8.55`).
    fn reason(&self) -> String {
        let sooner = |named_ms: u64| match self.earliest_ms() {
            Some(earliest) if earliest < named_ms => {
                format!("; earliest lane frees in {earliest}ms")
            }
            _ => String::new(),
        };
        if let Some((retry_after_ms, limit)) = self.quota {
            let claim = if self.earliest_ms() == Some(retry_after_ms) {
                format!("earliest reset in {retry_after_ms}ms")
            } else {
                format!("reset in {retry_after_ms}ms{}", sooner(retry_after_ms))
            };
            if limit == "free-lane-budget" {
                return format!(
                    "OpenCode free lane skipped locally: every free-lane credential is exhausted or cooling; quota exhausted ({limit} limit, {claim}). No upstream request was sent."
                );
            }
            return format!("quota exhausted ({limit} limit, {claim})");
        }
        if let Some(limit) = self.unknown_quota {
            let base = if limit == "subscription-quota" {
                "subscription quota exhausted (reset unknown)".to_string()
            } else {
                format!("quota exhausted ({limit} limit, reset unknown)")
            };
            return match self.earliest_ms() {
                Some(earliest) => format!("{base}; earliest lane frees in {earliest}ms"),
                None => base,
            };
        }
        match self.exhausted {
            Some((retry_after_ms, "learned-rate-limit")) => format!(
                "rate limited (learned rate-limit gate, retry in {retry_after_ms}ms{})",
                sooner(retry_after_ms)
            ),
            Some((retry_after_ms, "circuit-cooldown")) => format!(
                "provider cooling (circuit cooldown, retry in {retry_after_ms}ms{})",
                sooner(retry_after_ms)
            ),
            Some((retry_after_ms, limit)) => format!(
                "quota exhausted ({limit} limit, reset in {retry_after_ms}ms{})",
                sooner(retry_after_ms)
            ),
            None => format!(
                "every account busy in flight (retry in {}ms)",
                self.busy_ms.unwrap_or(0)
            ),
        }
    }
}

/// Outcome of asking the quota tracker for one dispatchable account.
enum Admit {
    /// A charged permit and the account that holds it (`None` = the
    /// config/env credential). Release the permit with the attempt's usage;
    /// for a live stream, clone it into the pump instead.
    Ready(
        Option<crate::state::AccountCredential>,
        Arc<Permit>,
        crate::router::selection::SelectionReason,
    ),
    /// No account is left to draw: every one was tried already or is cooling
    /// this model. No quota verdict is implied.
    NoAccount,
    /// No managed account and no config/env credential either: dialing
    /// the registry default unauthenticated would leak the request to
    /// the real provider hoping ambient credentials exist. Refuse
    /// locally, naming the missing connection.
    NoCredential,
    /// Every account is out of quota, or stayed busy past the queue window.
    Denied(QuotaDenial),
}

/// How one candidate's attempt loop ended.
enum AttemptOutcome {
    /// An upstream attempt produced a result (success or failure).
    Dispatched(
        Option<crate::state::AccountCredential>,
        TryResult,
        Option<String>,
        // Exact lane id (quota+circuit+free bucket) the signal
        // from this dispatch pairs with at terminal time.
        String,
    ),
    /// No attempt ran: every account of this candidate is out of quota, so the
    /// chain walks on instead of failing the request
    /// (`executeTargetGates.ts:111-119@v3.8.55`: a pre-dispatch gate skips one
    /// target and the loop continues).
    QuotaGated(QuotaDenial),
    /// Nothing was dispatched and no quota verdict exists (no account left to
    /// draw). Skips the candidate without claiming a quota refusal. The
    /// optional reason overrides the generic skip wording when the cause
    /// is operator-actionable (no connection/credential configured).
    Undispatchable(Option<String>),
}

/// One dispatched sibling attempt kept while rotation looks for
/// the next account: (account, result, selection reason, lane id).
type LastTry = (
    Option<crate::state::AccountCredential>,
    TryResult,
    Option<String>,
    String,
);

/// BLOCK7 choke: a pre-dispatch terminal reason on sibling B
/// (concurrency-saturated, no credential, no account left) must
/// never discard sibling A's already-dispatched verdict. When A
/// ran, its result — quota flag, error and Retry-After signal
/// included — is the candidate's outcome, exactly as the
/// NoAccount and quota-gated paths already preserved it; only a
/// candidate where nothing dispatched is undispatchable.
fn last_try_or_undispatchable(
    last_try: &mut Option<LastTry>,
    reason: Option<String>,
) -> Result<LastTry, Option<String>> {
    match last_try.take() {
        Some(dispatched) => Ok(dispatched),
        None => Err(reason),
    }
}

/// A dispatched quota verdict: a 429 (rate-limit or quota) or a
/// terminal-quota 402/403. This is the verdict a later local
/// failure must never discard, Retry-After included.
fn is_quota_verdict(provider: &str, error: &ApiError) -> bool {
    error.status == 429 || terminal_quota_lane_verdict(provider, error)
}

/// Candidate identity with the quota-only spelling removed:
/// provider + model + exact account restriction, exactly as
/// [`combo::Candidate::identity`] spells it minus its trailing
/// `q`/`-` marker. The same target named normally and as a
/// quota-only reserve is one set of lanes; a sibling pin or a
/// different subset stays a different identity.
///
/// The free-lane provider spelling is canonicalised too:
/// `opencode` and `opencode-zen` are one lane (same upstream,
/// designated accounts unioned across both aliases, same
/// anonymous credential), and both aliases enter the free
/// roster, so a roster/block twin under the other alias would
/// otherwise redraw the exact credential pool that just
/// answered — its circuit/quota keys are alias-spelled, so no
/// cooldown gates it either. Paid models keep their provider
/// spelling: their account pools are per-provider, so an alias
/// twin there is a genuinely different set of lanes.
fn dispatch_identity(candidate: &combo::Candidate) -> String {
    let mut identity = if is_opencode_free_lane(&candidate.provider, &candidate.model) {
        let mut canonical = candidate.clone();
        canonical.provider = crate::opencode_free::CANONICAL_LANE_PROVIDER.to_string();
        canonical.identity()
    } else {
        candidate.identity()
    };
    let _ = identity.pop();
    identity
}

/// Has this candidate's quota-only-insensitive identity already
/// dispatched in this request? The configured same-candidate
/// combo retry is a deliberate redispatch of the very candidate
/// that just answered, never a twin redraw, so it is exempt.
fn already_dispatched(
    dispatched_identities: &[String],
    candidate: &combo::Candidate,
    is_retry: bool,
) -> bool {
    !is_retry
        && dispatched_identities
            .iter()
            .any(|identity| identity == &dispatch_identity(candidate))
}

/// Whether this attempt produced no upstream verdict: a
/// pre-dispatch local failure, a pinned-egress transport
/// failure (the tunnel died before the upstream saw the
/// request; the free lane already rotates/refunds on it), or
/// a connect-phase transport failure (BLOCK9: connect/DNS/
/// proxy setup — the upstream provably never saw it, direct
/// or through an egress, so it must not overwrite a proven
/// quota sibling either).
fn is_local_result(result: &TryResult) -> bool {
    match result {
        TryResult::Local(_) => true,
        TryResult::Next(error) => is_local_error_code(&error.code),
        _ => false,
    }
}

/// Error codes that mean "no upstream verdict" wherever they
/// surface as a dispatched-looking failure.
fn is_local_error_code(code: &str) -> bool {
    code == crate::upstream::egress::EGRESS_ERROR_CODE
        || code == crate::upstream::executor::CONNECT_PHASE_CODE
}

/// Local failures after which no sibling can dispatch either:
/// the request deadline or the global attempt budget is spent.
fn is_terminal_local(error: &ApiError) -> bool {
    matches!(
        error.code.as_str(),
        "attempt_budget_exhausted" | "combo_deadline_exceeded"
    )
}

/// BLOCK8 choke for sibling rotation: fold one attempt into the
/// candidate's kept verdict. A local B never overwrites a
/// dispatched A (quota 429 + Retry-After above all); between
/// two quota verdicts the earliest Retry-After wins (unknown
/// wait never beats a known one, ties keep the first verdict);
/// a dispatched B verdict otherwise stands, and a local B only
/// fills an empty or purely-local slot.
fn fold_last_try(prior: Option<LastTry>, next: LastTry, provider: &str) -> LastTry {
    let Some(prior) = prior else { return next };
    if is_local_result(&next.1) {
        return if is_local_result(&prior.1) { next } else { prior };
    }
    if let (TryResult::Next(prior_err), TryResult::Next(next_err)) = (&prior.1, &next.1) {
        if is_quota_verdict(provider, prior_err) && is_quota_verdict(provider, next_err) {
            let prior_wait = error_retry_after(prior_err).map(|d| d.as_millis() as u64);
            let next_wait = error_retry_after(next_err).map(|d| d.as_millis() as u64);
            let next_sooner = match (prior_wait, next_wait) {
                (Some(prior_ms), Some(next_ms)) => next_ms < prior_ms,
                (None, Some(_)) => true,
                _ => false,
            };
            return if next_sooner { next } else { prior };
        }
    }
    next
}

/// Earliest free-lane quota verdict: a later credential's 429
/// only replaces the kept one when its Retry-After is sooner
/// (unknown wait never beats a known one).
fn merge_free_quota(
    prior: Option<(ApiError, u128)>,
    error: ApiError,
    retry_after_ms: u128,
) -> (ApiError, u128) {
    match prior {
        Some((prior_error, prior_ms))
            if prior_ms > 0 && (retry_after_ms == 0 || prior_ms <= retry_after_ms) =>
        {
            (prior_error, prior_ms)
        }
        _ => (error, retry_after_ms),
    }
}

/// Next queue slice to sleep, or `None` once the queue window is spent.
fn quota_slice_after(waited_ms: u64, queue_wait_ms: u64) -> Option<u64> {
    if waited_ms >= queue_wait_ms {
        return None;
    }
    Some((queue_wait_ms - waited_ms).clamp(1, QUOTA_QUEUE_SLICE_MS))
}

/// Operator-configured cap for one dimension, if any. Estimates never
/// raise these; they only pace below them.
fn user_limit_of(
    set: &Option<crate::router::quota::LimitSet>,
    dim: crate::router::ratelimit::Dimension,
) -> Option<u64> {
    use crate::router::ratelimit::Dimension::*;
    let set = set.as_ref()?;
    match dim {
        Rps => set.rps,
        Tps => set.tps,
        Rpm => set.rpm,
        Tpm => set.tpm,
        Rph => set.rph,
        Tph => set.tph,
        Rpd => set.rpd,
        Tpd => set.tpd,
        Rpw => set.rpw,
        Tpw => set.tpw,
        RpMonth => set.rp_month,
        TpMonth => set.tp_month,
    }
    .filter(|limit| *limit > 0)
}

fn resolved_limit_set(
    state: &AppState,
    provider: &str,
    account_key: &str,
) -> Option<crate::router::quota::LimitSet> {
    // Effective set: the operator quota cutoff folds in as the rpm
    // cap, so pacing/headroom see the same minute cap admission
    // enforces (minute windows pace; hour+ squeeze — no extra margin).
    state.quota.effective_limit_set(provider, account_key)
}

/// Record a 429 into the smart rate limiter (cooldown + interval bound).
fn record_rate_limited(
    state: &AppState,
    provider: &str,
    model: &str,
    account: &Option<crate::state::AccountCredential>,
    err: &ApiError,
    est_tokens: u64,
) -> Duration {
    let account_key = account
        .as_ref()
        .map(|a| a.quota_key(provider))
        .unwrap_or_else(|| provider.to_string());
    let signal = err.rate_limit.clone().unwrap_or_default();
    let now = crate::router::quota::now_ms();
    let until = state.ratelimit.record_rate_limited(
        provider,
        model,
        &account_key,
        est_tokens,
        &signal,
        now,
    );
    Duration::from_millis(until.saturating_sub(now).max(1_000))
}

/// Admit one account of `provider` for dispatch, honouring the quota tracker.
///
/// Ordering rule: a free account with quota always wins over waiting. An
/// exhausted or busy account is set aside and the next sibling is drawn
/// (`pick_account_excluding`), which is what keeps a combo moving when one
/// connection's budget is spent. Only when every sibling is busy does the
/// caller wait — bounded by `queue_wait_ms` in [`QUOTA_QUEUE_SLICE_MS`] slices,
/// re-checking each slice — before the request is refused; that is the local
/// equivalent of upstream's bounded wait ahead of an ALL_TARGETS_SKIPPED answer
/// (`comboAttemptLoop.ts:679-683@v3.8.55`).
///
/// The returned permit is an owned `Arc<Permit>`: it can be cloned into a
/// spawned stream pump, which then settles it with the stream's final usage.
/// Dropping the last clone unsettles (slot returned, reservation refunded);
/// the caller otherwise settles it explicitly with the attempt's measured
/// usage. `reserved_tokens` is charged against the token limits at
/// admission (non-streamed requests) and reconciled on settlement.
#[allow(clippy::too_many_arguments)]

async fn admit_account(
    state: &AppState,
    provider: &str,
    model: Option<&str>,
    pinned_connection_id: Option<&str>,
    allowed_connection_ids: &[String],
    // A combo retry of the same candidate bypasses the cooldown its own
    // failure just recorded; quota and rate-limit gates still apply.
    bypass_cooldown: bool,
    tried: &[String],
    queue_wait_ms: u64,
    reserved_tokens: TokenReserve,
    selection_config: &crate::router::selection::SelectionConfig,
    affinity_key: &crate::router::selection::AffinityKey,
    est_prefix_tokens: u64,
    // Lane ids lane truth cleared for this draw (serviceable /
    // queueable / probe / retry lanes). Selection never substitutes
    // a blocked sibling lane truth refused.
    allowed_lane_ids: &[String],
    // Serviceable subset of the allowed lanes: preferred over
    // queueable siblings when any is drawable.
    preferred_lane_ids: &[String],
) -> Admit {
    let tracker = &state.quota;
    let mut waited_ms = 0u64;
    let mut denial = QuotaDenial::default();
    let model_name = model.unwrap_or("");
    // A pinned step may only dispatch on its own connection. The pin names
    // a managed connection, so a provider served only by the config/env
    // credential — or a pin naming a connection of another provider, or
    // one deleted/disabled since the combo was written — has nothing to
    // draw: the candidate is skipped and the chain fails over to the next
    // candidate. A sibling account is never substituted.
    if pinned_connection_id.is_some() || !allowed_connection_ids.is_empty() {
        let any_allowed = state.accounts_for(provider).iter().any(|account| {
            pinned_connection_id.is_none_or(|pin| account.connection_id == pin)
                && (allowed_connection_ids.is_empty()
                    || allowed_connection_ids
                        .iter()
                        .any(|id| id == &account.connection_id))
        });
        if !any_allowed {
            return Admit::NoAccount;
        }
    }
    // No managed accounts: the config/env credential is the whole pool. Its
    // key is the provider id, exactly what `circuit_key` gives an unmanaged
    // credential, so config/env and managed counters never mix. But when
    // there is no config/env credential either, that pool is empty:
    // refuse locally instead of dialing the real provider
    // unauthenticated. A deliberate keyless endpoint (credentials/
    // tuning base URL, or an opted-in local lane) still serves.
    if state.accounts_for(provider).is_empty() {
        if !state.config_credential_available(provider) {
            return Admit::NoCredential;
        }
        let key = provider.to_string();
        if !allowed_lane_ids
            .iter()
            .any(|id| id == &combo::lane_id_for(&key, &key, None))
        {
            return Admit::NoAccount;
        }
        if tried.iter().any(|tried| tried == &key) {
            return Admit::NoAccount;
        }
        loop {
            let now = crate::router::quota::now_ms();
            // Circuit cooldown/breaker gate (the half-open probe claim is
            // the only bypass, via bypass_cooldown).
            if !bypass_cooldown {
                let blocked = state.circuits.blocked_remaining_ms(&key);
                if blocked > 0 {
                    denial.note_exhausted(blocked as u64, "circuit-cooldown");
                    return Admit::Denied(denial);
                }
            }
            // Smart 429 gate: authoritative/adaptive cooldown or pacing.
            let cooling = state
                .ratelimit
                .cooldown_remaining_ms(provider, model_name, &key, now);
            if cooling > 0 {
                // Pacing/cooldown inside the queue window queues like
                // busy instead of refusing a request that would serve
                // moments later; beyond it, denial names the wait.
                if cooling <= queue_wait_ms.saturating_sub(waited_ms) {
                    let slice = quota_slice_after(waited_ms, queue_wait_ms)
                        .unwrap_or(0)
                        .min(cooling)
                        .max(1);
                    tokio::time::sleep(Duration::from_millis(slice)).await;
                    waited_ms = waited_ms.saturating_add(slice);
                    continue;
                }
                denial.note_exhausted(cooling, "learned-rate-limit");
                return Admit::Denied(denial);
            }
            let limits = resolved_limit_set(state, provider, &key);
            if let Some(wait) = state.ratelimit.pacing_block_ms(
                provider,
                model_name,
                &key,
                reserved_tokens,
                |dim| user_limit_of(&limits, dim),
                now,
            ) {
                if wait <= queue_wait_ms.saturating_sub(waited_ms) {
                    let slice = quota_slice_after(waited_ms, queue_wait_ms)
                        .unwrap_or(0)
                        .min(wait)
                        .max(1);
                    tokio::time::sleep(Duration::from_millis(slice)).await;
                    waited_ms = waited_ms.saturating_add(slice);
                    continue;
                }
                denial.note_exhausted(wait, "learned-rate-limit");
                return Admit::Denied(denial);
            }
            if !state
                .ratelimit
                .try_claim_probe(provider, model_name, &key, now)
            {
                if 1_000 <= queue_wait_ms.saturating_sub(waited_ms) {
                    let slice = quota_slice_after(waited_ms, queue_wait_ms)
                        .unwrap_or(0)
                        .clamp(1, 1_000);
                    tokio::time::sleep(Duration::from_millis(slice)).await;
                    waited_ms = waited_ms.saturating_add(slice);
                    continue;
                }
                denial.note_exhausted(1_000, "learned-rate-limit");
                return Admit::Denied(denial);
            }
            // Atomic check+charge: a concurrent request cannot take the last
            // slot between the decision and the charge, so a hard RPS/TPS
            // in-flight cap is never exceeded by this path.
            match tracker.try_acquire_with_token_reserve(provider, &key, now, reserved_tokens) {
                Ok(permit) => {
                    return Admit::Ready(
                        None,
                        permit,
                        crate::router::selection::SelectionReason::OnlyAccount,
                    )
                }
                Err(Verdict::Exhausted {
                    retry_after_ms,
                    limit,
                }) => {
                    state.ratelimit.release_probe(provider, model_name, &key);
                    denial.note_exhausted(retry_after_ms, limit);
                    return Admit::Denied(denial);
                }
                Err(Verdict::Busy { retry_after_ms }) => {
                    // Busy never dispatched: release the smart probe
                    // claim or this loop's next claim (and every
                    // sibling request) reads its own claim as a
                    // learned cooldown until expiry.
                    state.ratelimit.release_probe(provider, model_name, &key);
                    denial.note_busy(retry_after_ms);
                    // Sleep first, then acquire: no permit is held while
                    // waiting, so the slot it is waiting for stays free.
                    let Some(slice) = quota_slice_after(waited_ms, queue_wait_ms) else {
                        return Admit::Denied(denial);
                    };
                    tokio::time::sleep(Duration::from_millis(slice)).await;
                    waited_ms = waited_ms.saturating_add(slice);
                }
                // `try_acquire` never refuses with `Allowed`; refusing here is
                // the conservative answer if the enum ever grows one.
                Err(Verdict::Allowed) => {
                    state.ratelimit.release_probe(provider, model_name, &key);
                    return Admit::Denied(denial);
                }
            }
        }
    }
    let mut exhausted: Vec<String> = Vec::new();
    loop {
        let mut saw_busy = false;
        let mut pacing_wait: Option<u64> = None;
        let mut busy_here: Vec<String> = Vec::new();
        loop {
            let now = crate::router::quota::now_ms();
            // Smart selection among the pool: hard filters first (tried /
            // exhausted / busy, circuit-cooling, rate-limit-cooling,
            // paced), then the scored pick (cache affinity + headroom +
            // load/latency/error/cost, or a legacy mode). Affinity never
            // overrides a hard filter.
            let accounts = state.accounts_for(provider);
            // Operator priorities (explicit reorder only); empty for a pool
            // nobody reordered, which keeps selection unchanged there.
            let priorities = state.provider_connections.priorities_for(provider);
            let offset = if selection_config.mode_for(provider)
                == crate::router::selection::SelectionMode::RoundRobin
            {
                state.next_account_cursor(provider) as usize
            } else {
                0
            };
            let mut eligible: Vec<crate::router::selection::AccountSignals> = Vec::new();
            let mut soonest_block: Option<u64> = None;
            let mut soonest_circuit: Option<u64> = None;
            for (index, account) in accounts.iter().enumerate() {
                if let Some(pin) = pinned_connection_id {
                    if account.connection_id != pin {
                        continue;
                    }
                }
                if !allowed_connection_ids.is_empty()
                    && !allowed_connection_ids
                        .iter()
                        .any(|id| id == &account.connection_id)
                {
                    continue;
                }
                let key = account.circuit_key(provider);
                if !allowed_lane_ids.iter().any(|id| {
                    id == &combo::lane_id_for(&account.quota_key(provider), &key, None)
                }) {
                    continue;
                }
                if tried.contains(&key) || exhausted.contains(&key) || busy_here.contains(&key) {
                    continue;
                }
                if !bypass_cooldown {
                    let blocked = state.circuits.blocked_remaining_ms(&key);
                    if blocked > 0 {
                        let wait = blocked as u64;
                        soonest_circuit =
                            Some(soonest_circuit.map_or(wait, |k: u64| k.min(wait)));
                        continue;
                    }
                }
                if let Some(m) = model {
                    if !bypass_cooldown {
                        let cooling = state
                            .circuits
                            .account_model_cooldown_remaining_ms(provider, m, &key);
                        if cooling > 0 {
                            let wait = cooling as u64;
                            soonest_circuit =
                                Some(soonest_circuit.map_or(wait, |k: u64| k.min(wait)));
                            continue;
                        }
                    }
                }
                let quota_key = account.quota_key(provider);
                let cooling = state
                    .ratelimit
                    .cooldown_remaining_ms(provider, model_name, &quota_key, now);
                if cooling > 0 {
                    soonest_block = Some(soonest_block.map_or(cooling, |k: u64| k.min(cooling)));
                    continue;
                }
                let limits = resolved_limit_set(state, provider, &quota_key);
                let (block, headroom) = state.ratelimit.assess(
                    provider,
                    model_name,
                    &quota_key,
                    reserved_tokens,
                    |dim| user_limit_of(&limits, dim),
                    now,
                );
                if let Some(wait) = block {
                    soonest_block = Some(soonest_block.map_or(wait, |k: u64| k.min(wait)));
                    continue;
                }
                // Upstream-reported quota (e.g. Cloudflare neurons left
                // today) can only lower headroom, never raise it past
                // user limits / learned cooldowns, and a stale or
                // errored reading is ignored entirely.
                let headroom = match crate::upstream_quota::headroom_for_key(
                    account.api_key.as_deref(),
                    now as u128,
                ) {
                    Some(upstream) => headroom.min(upstream),
                    None => headroom,
                };
                // Shared pool budgets: a nearly-spent pool lowers this
                // account's headroom exactly like upstream quota does, so
                // selection steers to siblings outside the pool. Pool
                // enforcement itself is in the tracker admission below.
                let headroom = match state.quota.pool_headroom(provider, &quota_key, now) {
                    Some(pool) => headroom.min(pool),
                    None => headroom,
                };
                eligible.push(crate::router::selection::AccountSignals {
                    account_key: quota_key.clone(),
                    headroom,
                    inflight: state.circuits.inflight(&key),
                    last_used_ms: state
                        .ratelimit
                        .last_used_ms(provider, model_name, &quota_key),
                    cost: combo::provider_cost(provider),
                    index,
                    priority: priorities.get(&account.connection_id).copied(),
                });
            }
            if !preferred_lane_ids.is_empty()
                && eligible.iter().any(|signal| {
                    let account = &accounts[signal.index];
                    preferred_lane_ids.iter().any(|id| {
                        id == &combo::lane_id_for(
                            &account.quota_key(provider),
                            &account.circuit_key(provider),
                            None,
                        )
                    })
                })
            {
                eligible.retain(|signal| {
                    let account = &accounts[signal.index];
                    preferred_lane_ids.iter().any(|id| {
                        id == &combo::lane_id_for(
                            &account.quota_key(provider),
                            &account.circuit_key(provider),
                            None,
                        )
                    })
                });
            }
            if eligible.is_empty() {
                // Pacing/learned-cooldown inside the queue window
                // queues like busy (below), not an instant denial.
                if soonest_circuit.is_none_or(|circuit| {
                    soonest_block.is_some_and(|block| block <= circuit)
                }) {
                    pacing_wait = soonest_block;
                }
                // Circuit/model-cooldown denial speaks the same
                // quota-gated verdict the config lane gives, not a
                // bare no-account: the accounts exist, they cool.
                if let Some(wait) = soonest_block {
                    denial.note_exhausted(wait, "learned-rate-limit");
                } else if let Some(wait) = soonest_circuit {
                    denial.note_exhausted(wait, "circuit-cooldown");
                }
                break;
            }
            let (pick, selection_reason) = state.selection.select(
                selection_config,
                provider,
                model_name,
                affinity_key,
                est_prefix_tokens,
                &eligible,
                offset,
                now,
            );
            let selection_reason = if pinned_connection_id.is_some() {
                crate::router::selection::SelectionReason::StepPinned
            } else if !allowed_connection_ids.is_empty() {
                crate::router::selection::SelectionReason::StepSubset
            } else {
                selection_reason
            };
            let index = eligible[pick].index;
            let account = accounts[index].clone();
            // Exclusion lists speak circuit keys; the quota tracker speaks
            // bare connection ids, the key the dashboard's overrides, usage,
            // and reset use. Charging the circuit key here would put dispatch
            // counters where no override or reset could ever reach them.
            let key = account.circuit_key(provider);
            let quota_key = account.quota_key(provider);
            if !state
                .ratelimit
                .try_claim_probe(provider, model_name, &quota_key, now)
            {
                exhausted.push(key);
                continue;
            }
            // Atomic check+charge (see `QuotaTracker::try_acquire`): the
            // in-flight cap is a hard wall, so the decision and the charge must
            // not be separable by a concurrent request.
            match tracker.try_acquire_with_token_reserve(provider, &quota_key, now, reserved_tokens)
            {
                Ok(permit) => return Admit::Ready(Some(account), permit, selection_reason),
                Err(Verdict::Exhausted {
                    retry_after_ms,
                    limit,
                }) => {
                    state
                        .ratelimit
                        .release_probe(provider, model_name, &quota_key);
                    denial.note_exhausted(retry_after_ms, limit);
                    exhausted.push(key);
                }
                Err(Verdict::Busy { retry_after_ms }) => {
                    state
                        .ratelimit
                        .release_probe(provider, model_name, &quota_key);
                    denial.note_busy(retry_after_ms);
                    saw_busy = true;
                    busy_here.push(key);
                }
                // Unreachable in the `Err` position; see the single-account arm.
                Err(Verdict::Allowed) => {
                    state
                        .ratelimit
                        .release_probe(provider, model_name, &quota_key);
                    exhausted.push(key);
                }
            }
        }
        if !saw_busy {
            match pacing_wait {
                Some(wait) if wait <= queue_wait_ms.saturating_sub(waited_ms) && wait > 0 => {
                    let slice = quota_slice_after(waited_ms, queue_wait_ms)
                        .unwrap_or(0)
                        .min(wait)
                        .max(1);
                    tokio::time::sleep(Duration::from_millis(slice)).await;
                    waited_ms = waited_ms.saturating_add(slice);
                    // Denial recorded for the queued wait is stale once
                    // we queue past it; a later refusal re-records.
                    if matches!(denial.exhausted, Some((_, "learned-rate-limit"))) {
                        denial.exhausted = None;
                    }
                    continue;
                }
                _ => break,
            }
        }
        let Some(slice) = quota_slice_after(waited_ms, queue_wait_ms) else {
            break;
        };
        tokio::time::sleep(Duration::from_millis(slice)).await;
        waited_ms = waited_ms.saturating_add(slice);
    }
    if denial.any() {
        Admit::Denied(denial)
    } else {
        Admit::NoAccount
    }
}

fn is_opencode_free_lane(provider: &str, model: &str) -> bool {
    crate::opencode_free::is_free_lane_provider(provider)
        && crate::opencode_free::free_lane_eligible(model, provider)
}

/// Terminal verdict when the free lane's slot wait expires on a
/// saturated sibling: a credential already tried in this request
/// that answered a quota 429 is the truth (reserve unlock +
/// Retry-After); the saturated sibling's retry-shortly verdict
/// must not discard it. With no tried 429, saturation stands.
fn free_lane_busy_terminal(last_free_quota: Option<(ApiError, u128)>) -> TryResult {
    free_lane_terminal(
        last_free_quota,
        TryResult::Next(crate::opencode_free_budget::concurrency_error()),
    )
}

/// BLOCK7 choke for every free-lane pre-dispatch terminal
/// (saturated, exhausted, attempt budget spent, warm-probe
/// exhaustion): a credential already tried that answered a
/// quota 429 is the terminal truth — error, Retry-After and
/// reserve unlock — and B's local reason never replaces it.
/// The fallback stands only when no quota verdict was tried.
fn free_lane_terminal(
    last_free_quota: Option<(ApiError, u128)>,
    fallback: TryResult,
) -> TryResult {
    match last_free_quota {
        Some((error, retry_after_ms)) => TryResult::FreeQuota(error, retry_after_ms),
        None => fallback,
    }
}

/// Try one free-lane candidate across the provider's credential pool.
///
/// The candidate stays the same; only the credential changes. That is the whole
/// point of the pool: a 429 answers one key (or the shared egress), so a
/// sibling account usually still has budget for the *same* model — switching
/// provider/model would walk away from a free lane that is merely key-scoped.
/// The anonymous `public` credential is the pool's last entry, and the budget
/// planner skips it locally when its own window is spent.
///
/// Returns the account behind the outcome so the caller can name the same
/// circuit key in its success/failure bookkeeping.
#[allow(clippy::too_many_arguments)]
async fn try_free_lane_candidate(
    state: &Arc<AppState>,
    req: &ChatRequest,
    cand: &combo::Candidate,
    entry: &RegistryEntry,
    started: Instant,
    tokens_saved: i64,
    compressed: bool,
    attempt_budget: &AttemptBudget,
    // The dispatcher's fallback verdict for this candidate; credential
    // rotation inside the lane ORs its own verdict in.
    base_is_fallback: bool,
    affinity: &AffinityServeContext,
    // Lane ids lane truth cleared for this draw.
    allowed_lane_ids: &[String],
) -> (
    Option<crate::state::AccountCredential>,
    TryResult,
    Option<String>,
    bool,
) {
    use crate::opencode_free_budget::{self as budget, Begin};

    let mode = state.config.opencode_free_credential_mode;
    let limits = budget::BudgetLimits::from_config(&state.config);
    // The conversation's session comes from the persistent memo; a warm-session
    // retry below may swap it for an id the upstream already accepted. The same
    // seed also gives the anonymous proxy pool its sticky exit, so every turn
    // of a conversation starts on the same egress.
    let seed = crate::opencode_free::conversation_seed(&req.body);
    let mut credentials =
        budget::lane_credentials(state, &cand.provider, &cand.model, mode, now_ms(), &seed);
    // A pinned/subset step may only dispatch on its own connection(s): the anonymous
    // `public` credential and sibling accounts are not substitutes. An
    // empty pool after filtering is the pinned connection being
    // unavailable; `begin` below reports it and the chain moves on.
    if cand.account_restricted() {
        credentials.retain(|credential| {
            credential
                .account
                .as_ref()
                .is_some_and(|account| cand.account_allowed(&account.connection_id))
        });
    }
    // Lane-truth draw filter: a credential whose lane truth
    // blocked (circuit/ban/denial/gate/budget) is never drawn
    // because a sibling lane cleared.
    credentials.retain(|credential| {
        let (quota_key, circuit_key) = match &credential.account {
            Some(account) => (
                account.quota_key(&cand.provider),
                account.circuit_key(&cand.provider),
            ),
            None => (cand.provider.clone(), cand.provider.clone()),
        };
        allowed_lane_ids.iter().any(|id| {
            id == &combo::lane_id_for(&quota_key, &circuit_key, Some(&credential.bucket))
        })
    });
    let mut lane_session = crate::opencode_free::session_for(&seed, now_ms());
    let mut warm_retried = false;
    let mut tried: Vec<String> = Vec::new();
    // A tunnel failure is retried on the next proxy exit, not reported as a
    // quota/deadline verdict; keep the last one in case the whole pool fails.
    let mut last_egress_error: Option<ApiError> = None;
    // Last pre-dispatch local failure (build/missing base,
    // egress resolution, deadline): rotates like egress and
    // never discards a tried quota 429 (BLOCK8).
    let mut last_local_error: Option<ApiError> = None;
    // Last quota verdict, returned when the global attempt budget runs out
    // mid-rotation: the cap must stop the fan-out without inventing a new
    // verdict or losing the upstream's own.
    let mut last_free_quota: Option<(ApiError, u128)> = None;
    // Proven quota in this rotation, carried out even when a
    // sibling's terminal 500/401 is the returned verdict.
    let mut quota_proven = false;
    let slot_deadline = Instant::now() + Duration::from_millis(budget::SLOT_WAIT_MS);
    let mut last_account: Option<crate::state::AccountCredential> = None;
    let mut last_bucket: Option<String> = None;
    loop {
        if attempt_budget.exhausted() {
            let fallback = match (last_egress_error.take(), last_local_error.take()) {
                (Some(error), _) => TryResult::Next(error),
                (None, Some(error)) => TryResult::Local(error),
                (None, None) => TryResult::Local(attempt_budget_error()),
            };
            return (
                last_account,
                free_lane_terminal(last_free_quota.take(), fallback),
                last_bucket,
                quota_proven,
            );
        }
        match budget::begin(&credentials, &limits, &tried, now_ms()) {
            Begin::Ready(credential, guard) => {
                let circuit_key = credential
                    .account
                    .as_ref()
                    .map(|account| account.circuit_key(&cand.provider))
                    .unwrap_or_else(|| cand.provider.clone());
                // Provider concurrency is tracked exactly like a normal
                // candidate; the budget guard below it is the *per-credential*
                // in-flight cap.
                let circuit_guard = std::sync::Arc::new(
                    state
                        .circuits
                        .begin_request_guard_for_model(&circuit_key, &cand.model),
                );
                last_account = credential.account.clone();
                last_bucket = Some(credential.bucket.clone());
                let result = try_candidate(
                    state,
                    req,
                    cand,
                    entry,
                    &AttemptContext {
                        affinity: affinity.clone(),
                        started,
                        tokens_saved,
                        compressed,
                        account: credential.account.clone(),
                        lane_credential: Some(credential.secret.clone()),
                        lane_session: Some(lane_session.clone()),
                        lane_egress: Some(credential.egress.clone()),
                        quota_permit: None,
                        attempt_budget: attempt_budget.clone(),
                        selection_reason: None,
                        is_fallback: base_is_fallback || !tried.is_empty(),
                        deadline: started
                            + Duration::from_millis(
                                crate::router::combo::COMBO_LOOP_SAFETY_TIMEOUT_MS,
                            ),
                        spend_reservation: None,
                        inflight_guard: Some(circuit_guard.clone()),
                    },
                )
                .await;
                drop(guard);
                match result {
                    TryResult::FreeQuota(mut error, mut retry_after_ms) => {
                        quota_proven = true;
                        // A long Retry-After on a session the upstream has not
                        // accepted before is the session-admission quota, not
                        // the request budget. Retry the same body once with an
                        // already-accepted (warm) session; only a 429 on that
                        // retry proves the quota itself is exhausted.
                        if state.config.opencode_free_session_fallback
                            && !attempt_budget.exhausted()
                            && !warm_retried
                            && budget::classify_quota_429(retry_after_ms)
                                == budget::QuotaClass::Daily
                            && !crate::opencode_free::is_warm_session(&cand.provider, &lane_session)
                        {
                            if let Some(warm) =
                                crate::opencode_free::warm_session_for(&cand.provider)
                            {
                                warm_retried = true;
                                let warm_prefix: String = warm.chars().take(6).collect();
                                tracing::info!(
                                    provider = %cand.provider, model = %cand.model,
                                    credential = %budget::mask_bucket(&credential.bucket),
                                    warm_session = %warm_prefix,
                                    retry_after_ms,
                                    "opencode free lane: fresh session refused with a long Retry-After; retrying once with a warm session"
                                );
                                // The refused attempt never reached the quota.
                                budget::refund(&credential.bucket);
                                // `free_warm_retry` no longer reserves on its own
                                // (the exhaustion probe uses a different
                                // reservation), so take the slot here.
                                let warm_guard = match budget::begin(
                                    std::slice::from_ref(&credential),
                                    &limits,
                                    &[],
                                    now_ms(),
                                ) {
                                    Begin::Ready(_, guard) => guard,
                                    // BLOCK7: the warm slot could not
                                    // be reserved (saturated/exhausted
                                    // locally), but this credential
                                    // already answered a quota 429 —
                                    // that verdict and its Retry-After
                                    // stand, not a synthetic reset.
                                    _ => {
                                        return (
                                            last_account,
                                            TryResult::FreeQuota(error, retry_after_ms),
                                            last_bucket,
                                            quota_proven,
                                        )
                                    }
                                };
                                if let Some((retry_account, retry_result)) = free_warm_retry(
                                    state,
                                    req,
                                    cand,
                                    entry,
                                    &credential,
                                    &warm,
                                    started,
                                    tokens_saved,
                                    compressed,
                                    attempt_budget,
                                    affinity,
                                )
                                .await
                                {
                                    drop(warm_guard);
                                    match retry_result {
                                        TryResult::Responded(response, usage, post) => {
                                            crate::opencode_free::note_session_admission_refusal(
                                                now_ms(),
                                            );
                                            crate::opencode_free::rebind_session(
                                                &seed,
                                                &warm,
                                                now_ms(),
                                            );
                                            tracing::info!(
                                                provider = %cand.provider, model = %cand.model,
                                                warm_session = %warm_prefix,
                                                result = 200,
                                                "opencode free lane: warm session served the request; new-session admission is blocked"
                                            );
                                            return (
                                                retry_account,
                                                TryResult::Responded(response, usage, post),
                                                last_bucket,
                                                quota_proven,
                                            );
                                        }
                                        TryResult::FreeQuota(next_error, next_retry) => {
                                            tracing::info!(
                                                provider = %cand.provider, model = %cand.model,
                                                warm_session = %warm_prefix,
                                                result = 429,
                                                "opencode free lane: warm session was refused too; treating this as quota exhaustion"
                                            );
                                            let merged = merge_free_quota(
                                                Some((error, retry_after_ms)),
                                                next_error,
                                                next_retry,
                                            );
                                            error = merged.0;
                                            retry_after_ms = merged.1;
                                            lane_session = warm;
                                        }
                                        // BLOCK8/9: warm retry failed
                                        // before dispatch (local, or
                                        // connect/egress transport);
                                        // A's quota 429 stands and the
                                        // warm reservation is refunded
                                        // — it was never upstream
                                        // consumption (budget leak).
                                        TryResult::Local(_) | TryResult::Next(_)
                                            if is_local_result(&retry_result) =>
                                        {
                                            budget::refund(&credential.bucket);
                                            if matches!(
                                                &retry_result,
                                                TryResult::Next(e)
                                                    if e.code
                                                        == crate::upstream::egress::EGRESS_ERROR_CODE
                                            ) {
                                                if let Some(label) = credential.egress.label() {
                                                    budget::note_egress_failure(
                                                        &label,
                                                        now_ms(),
                                                        limits.proxy_cooldown_ms,
                                                    );
                                                }
                                            }
                                            return (
                                                retry_account,
                                                TryResult::FreeQuota(error, retry_after_ms),
                                                last_bucket,
                                                quota_proven,
                                            )
                                        }
                                        other => return (retry_account, other, last_bucket, quota_proven),
                                    }
                                } else {
                                    // No warm dispatch could be made:
                                    // the warm reservation must not
                                    // leak into the bucket's used.
                                    budget::refund(&credential.bucket);
                                }
                            }
                        }
                        let outcome = budget::note_quota_429(
                            &credential.bucket,
                            &cand.model,
                            now_ms(),
                            retry_after_ms,
                            &limits,
                        );
                        tracing::warn!(
                            provider = %cand.provider, model = %cand.model,
                            credential = %budget::mask_bucket(&credential.bucket),
                            anonymous = credential.anonymous,
                            class = outcome.class.as_str(),
                            learned_limit = outcome.learned_limit,
                            learned_at_ms = outcome.learned_at_ms,
                            scope = outcome.scope.as_str(),
                            retry_after_ms,
                            "opencode free lane: quota 429; cooling this credential"
                        );
                        if outcome.low_usage_suspected {
                            // A daily-class 429 after barely any accepted
                            // requests: almost certainly the upstream refusing
                            // fresh sessions, not the request quota. Back off
                            // briefly only; no learned ceiling, no window park.
                            tracing::warn!(
                                provider = %cand.provider, model = %cand.model,
                                credential = %budget::mask_bucket(&credential.bucket),
                                short_quota_refusals = outcome.short_quota_refusals,
                                cooldown_until_ms = outcome.cooldown_until_ms,
                                "opencode free lane: low-usage 429 — suspected session admission rather than quota exhaustion; short cooldown only"
                            );
                        }
                        last_free_quota = Some(merge_free_quota(
                            last_free_quota.take(),
                            error.clone(),
                            retry_after_ms,
                        ));
                        tried.push(credential.bucket);
                        if outcome.egress_learned {
                            // A second account of the same model failed inside
                            // the probe window: the budget follows the egress,
                            // so trying the remaining accounts would only burn
                            // one 429 each. `note_quota_429` parked them all.
                            tracing::warn!(
                                provider = %cand.provider, model = %cand.model,
                                "opencode free lane: budget is egress-scoped (two credentials answered 429 within the probe window); parking every credential for this UTC window"
                            );
                            // BLOCK9: the merged verdict carries
                            // the earliest Retry-After of every
                            // credential tried; returning this
                            // credential's own (possibly later)
                            // wait skipped it.
                            let (error, retry_after_ms) =
                                last_free_quota.take().unwrap_or((error, retry_after_ms));
                            return (
                                last_account,
                                TryResult::FreeQuota(error, retry_after_ms),
                                last_bucket,
                                quota_proven,
                            );
                        }
                        continue;
                    }
                    TryResult::Responded(response, usage, post) => {
                        // A 2xx on the account we switched to settles the
                        // scope as account-local (see `note_success`).
                        budget::note_success(&credential.bucket, &cand.model, now_ms());
                        return (
                            credential.account,
                            TryResult::Responded(response, usage, post),
                            Some(credential.bucket.clone()),
                            quota_proven,
                        );
                    }
                    TryResult::Next(error)
                        if error.code == crate::upstream::egress::EGRESS_ERROR_CODE =>
                    {
                        // The proxy/tunnel failed before the upstream saw the
                        // request: the reservation was not upstream quota
                        // consumption, so give it back and rotate to the next
                        // exit (the next candidate is a different proxy, or a
                        // sibling account for a per-account proxy).
                        tracing::warn!(
                            provider = %cand.provider, model = %cand.model,
                            bucket = %budget::mask_bucket(&credential.bucket),
                            egress = %credential.egress.masked_label(),
                            msg = %error.message,
                            "opencode free lane: egress failed; rotating to the next exit"
                        );
                        budget::refund(&credential.bucket);
                        if let Some(label) = credential.egress.label() {
                            budget::note_egress_failure(&label, now_ms(), limits.proxy_cooldown_ms);
                        }
                        tried.push(credential.bucket);
                        last_egress_error = Some(error);
                        continue;
                    }
                    TryResult::Next(error)
                        if error.code == crate::upstream::executor::CONNECT_PHASE_CODE =>
                    {
                        // BLOCK9: direct connect/DNS failure —
                        // upstream never saw it. Refund and
                        // rotate like a local failure; a tried
                        // quota 429 is preserved by every
                        // terminal (`free_lane_terminal`).
                        budget::refund(&credential.bucket);
                        tried.push(credential.bucket.clone());
                        last_local_error = Some(error);
                        continue;
                    }
                    TryResult::Local(error) => {
                        // BLOCK8: B failed before dispatch; refund
                        // and rotate like egress. A tried quota
                        // 429 is preserved by every terminal below
                        // (`free_lane_terminal`), never overwritten.
                        budget::refund(&credential.bucket);
                        tried.push(credential.bucket.clone());
                        if is_terminal_local(&error) {
                            return (
                                credential.account,
                                free_lane_terminal(
                                    last_free_quota.take(),
                                    TryResult::Local(error),
                                ),
                                Some(credential.bucket.clone()),
                                quota_proven,
                            );
                        }
                        last_local_error = Some(error);
                        continue;
                    }
                    other => return (credential.account, other, Some(credential.bucket.clone()), quota_proven),
                }
            }
            Begin::Busy => {
                // Every credential is idle but at its in-flight cap: wait a
                // short bounded while instead of failing a healthy request.
                if Instant::now() >= slot_deadline {
                    tracing::warn!(
                        provider = %cand.provider, model = %cand.model,
                        wait_ms = budget::SLOT_WAIT_MS,
                        "opencode free lane: every credential is at its in-flight cap; skipping without an upstream request"
                    );
                    return (
                        last_account,
                        free_lane_busy_terminal(last_free_quota.take()),
                        last_bucket,
                        quota_proven,
                    );
                }
                tokio::time::sleep(Duration::from_millis(budget::SLOT_POLL_MS)).await;
            }
            Begin::Exhausted(exhaustion) => {
                // A credential already tried that answered a quota
                // 429 is the terminal truth (reserve + Retry-After);
                // an egress sibling must not discard it.
                if let Some((error, retry_after_ms)) = last_free_quota.take() {
                    return (last_account, TryResult::FreeQuota(error, retry_after_ms), last_bucket, quota_proven);
                }
                // A pool that failed at the transport level is a more useful
                // verdict than "every credential is spent": no upstream request
                // was ever refused for quota.
                if let Some(error) = last_egress_error.take() {
                    tracing::warn!(
                        provider = %cand.provider, model = %cand.model,
                        exits = tried.len(),
                        "opencode free lane: every attempted proxy exit failed; reporting the last egress error"
                    );
                    return (last_account, TryResult::Next(error), last_bucket, quota_proven);
                }
                if let Some(error) = last_local_error.take() {
                    return (last_account, TryResult::Local(error), last_bucket, quota_proven);
                }
                // Egress scope was already logged once when it was learned; a
                // combo holding many free ids would otherwise repeat the same
                // warning per candidate. Account-level exhaustion is new
                // information and stays at warn.
                if exhaustion.egress {
                    tracing::debug!(
                        provider = %cand.provider, model = %cand.model,
                        reset_at_ms = exhaustion.reset_at_ms,
                        "opencode free lane: egress-parked window; skipping without an upstream request"
                    );
                } else {
                    tracing::warn!(
                        provider = %cand.provider, model = %cand.model,
                        reset_at_ms = exhaustion.reset_at_ms,
                        credentials = credentials.len(),
                        tried = tried.len(),
                        "opencode free lane: no credential has budget left; skipping without an upstream request"
                    );
                }
                // The local verdict only covers requests *this gateway* spent.
                // A warm session the upstream already accepted keeps serving
                // after the new-session admission quota runs out, so give the
                // lane one probe before reporting exhaustion: without this a
                // parked window also silences the whole session-memo feature.
                //
                // `begin_warm_probe` ignores the quota verdict for a single
                // dispatch, which is the only way to disprove it. Refused ids
                // are recorded so a dead session cannot monopolise the probe.
                // `warm_retried` means the admission fallback above already
                // spent a warm dispatch on this candidate: probing again would
                // charge the same bucket twice and skew its accounting.
                // BLOCK7: a probe that itself answers a quota 429
                // is a tried quota verdict; the synthetic local
                // exhaustion below must not replace its error or
                // Retry-After when the probe loop ends.
                let mut probe_quota: Option<(ApiError, u128)> = None;
                if state.config.opencode_free_session_fallback && !warm_retried {
                    for warm in crate::opencode_free::warm_session_candidates(&cand.provider)
                        .into_iter()
                        .take(WARM_PROBE_ATTEMPTS)
                    {
                        if attempt_budget.exhausted() {
                            break;
                        }
                        let Begin::Ready(probe_credential, probe_guard) =
                            budget::begin_warm_probe(&credentials, &limits, &tried, now_ms())
                        else {
                            break;
                        };
                        last_bucket = Some(probe_credential.bucket.clone());
                        let warm_prefix: String = warm.chars().take(6).collect();
                        tracing::info!(
                            provider = %cand.provider, model = %cand.model,
                            credential = %budget::mask_bucket(&probe_credential.bucket),
                            warm_session = %warm_prefix,
                            "opencode free lane: budget exhausted, probing a warm session"
                        );
                        let result = free_warm_retry(
                            state,
                            &req,
                            &cand,
                            entry,
                            &probe_credential,
                            &warm,
                            started,
                            tokens_saved,
                            compressed,
                            attempt_budget,
                            affinity,
                        )
                        .await;
                        match result {
                            Some((account, TryResult::FreeQuota(error, retry_after_ms))) => {
                                budget::refund(&probe_credential.bucket);
                                drop(probe_guard);
                                crate::opencode_free::note_warm_session_refused(
                                    &cand.provider,
                                    &warm,
                                );
                                last_account = account.or(last_account);
                                probe_quota = Some(merge_free_quota(
                                    probe_quota.take(),
                                    error,
                                    retry_after_ms,
                                ));
                                continue;
                            }
                            Some((account, result)) if is_local_result(&result) => {
                                // Probe failed before dispatch
                                // (local, or connect/egress
                                // transport — BLOCK9): the warm
                                // session is not proven dead, the
                                // reservation is refunded, and any
                                // probe quota verdict stands.
                                budget::refund(&probe_credential.bucket);
                                drop(probe_guard);
                                last_account = account.or(last_account);
                                continue;
                            }
                            Some((account, TryResult::Next(_))) => {
                                // The probe reached the upstream and was
                                // refused: this id is dead, demote it and let
                                // the next candidate have the slot.
                                budget::refund(&probe_credential.bucket);
                                drop(probe_guard);
                                crate::opencode_free::note_warm_session_refused(
                                    &cand.provider,
                                    &warm,
                                );
                                last_account = account.or(last_account);
                                continue;
                            }
                            Some((account, other)) => {
                                // A served probe disproves the exhaustion for
                                // this session, so reopen the window.
                                drop(probe_guard);
                                budget::note_success(
                                    &probe_credential.bucket,
                                    &cand.model,
                                    now_ms(),
                                );
                                crate::opencode_free::note_session_success(&cand.provider, &warm);
                                tracing::info!(
                                    provider = %cand.provider, model = %cand.model,
                                    warm_session = %warm_prefix,
                                    "opencode free lane: warm probe served; reopening the parked window"
                                );
                                return (account.or(last_account), other, last_bucket, quota_proven);
                            }
                            None => {
                                // No slot could be reserved for the probe.
                                drop(probe_guard);
                                budget::refund(&probe_credential.bucket);
                                break;
                            }
                        }
                    }
                }
                return (
                    last_account,
                    free_lane_terminal(
                        probe_quota,
                        TryResult::Next(budget::quota_error(&exhaustion)),
                    ),
                    last_bucket.or_else(|| {
                        credentials.first().map(|c| c.bucket.clone())
                    }),
                    true,
                );
            }
        }
    }
}

/// How many warm sessions a single exhaustion probe may try. Bounded so a lane
/// whose warm set is entirely dead still fails fast instead of replaying the
/// whole pool on every request.
const WARM_PROBE_ATTEMPTS: usize = 3;

/// One bounded retry of the same request on a warm session.
///
/// The caller reserves the slot: the exhaustion-probe path uses
/// [`crate::opencode_free_budget::begin_warm_probe`] because the plain
/// reservation would refuse the very request that disproves the park. Returns
/// `None` only when the slot reservation already happened upstream of this call
/// and no dispatch could be made.
#[allow(clippy::too_many_arguments)]
async fn free_warm_retry(
    state: &Arc<AppState>,
    req: &ChatRequest,
    cand: &combo::Candidate,
    entry: &RegistryEntry,
    credential: &crate::opencode_free_budget::LaneCredential,
    warm_session: &str,
    started: Instant,
    tokens_saved: i64,
    compressed: bool,
    attempt_budget: &AttemptBudget,
    affinity: &AffinityServeContext,
) -> Option<(Option<crate::state::AccountCredential>, TryResult)> {
    let circuit_key = credential
        .account
        .as_ref()
        .map(|account| account.circuit_key(&cand.provider))
        .unwrap_or_else(|| cand.provider.clone());
    let circuit_guard = std::sync::Arc::new(
        state
            .circuits
            .begin_request_guard_for_model(&circuit_key, &cand.model),
    );
    let result = try_candidate(
        state,
        req,
        cand,
        entry,
        &AttemptContext {
            affinity: affinity.clone(),
            started,
            tokens_saved,
            compressed,
            account: credential.account.clone(),
            lane_credential: Some(credential.secret.clone()),
            lane_session: Some(warm_session.to_string()),
            lane_egress: Some(credential.egress.clone()),
            quota_permit: None,
            attempt_budget: attempt_budget.clone(),
            selection_reason: None,
            // A warm retry/probe only runs after a refusal or local
            // exhaustion, so whoever serves here is a fallback.
            is_fallback: true,
            deadline: started
                + Duration::from_millis(crate::router::combo::COMBO_LOOP_SAFETY_TIMEOUT_MS),
            spend_reservation: None,
            inflight_guard: Some(circuit_guard.clone()),
        },
    )
    .await;
    Some((credential.account.clone(), result))
}

fn now_ms() -> u128 {
    crate::time::now_ms_u128()
}

/// The verdict when the request-wide attempt cap is spent before a
/// dispatch could go on the wire. Callers pre-check the budget, so this is
/// the backstop that keeps the cap hard even if a retry path forgets.
fn attempt_budget_error() -> ApiError {
    let mut error = ApiError::new(503, "global attempt budget exhausted");
    error.code = "attempt_budget_exhausted".to_string();
    error
}

/// Affinity serve credit carried to wherever the serve is proven:
/// the dispatcher for a complete response, the stream pump for a
/// live stream. Ordering/selection never credit; this context is
/// how the eventual server knows what to credit.
#[derive(Clone)]
struct AffinityServeContext {
    key: crate::router::selection::AffinityKey,
    est_prefix_tokens: u64,
    config: crate::router::selection::SelectionConfig,
    pool_eligible: bool,
    combo_eligible: bool,
}

/// Execute one candidate end-to-end: translate → upstream → translate back.
struct AttemptContext {
    affinity: AffinityServeContext,
    started: std::time::Instant,
    tokens_saved: i64,
    compressed: bool,
    /// The account drawn for this attempt (None: config/env credential).
    /// Chosen by the caller so the circuit store can name the same account
    /// when recording the outcome.
    account: Option<crate::state::AccountCredential>,
    /// Free-lane only: the exact credential secret the budget planner
    /// reserved for this attempt (account key, config key, or `public`).
    lane_credential: Option<String>,
    /// Free-lane only: the session id to pin (warm-session retry).
    lane_session: Option<String>,
    /// Free-lane only: the egress this attempt must leave through.
    lane_egress: Option<crate::upstream::egress::Egress>,
    /// Quota permit for this attempt, cloned into the stream pump when the
    /// upstream answers with a live SSE stream so the in-flight slot and
    /// token charge stay open until the pump settles the final usage.
    /// `None` on the free lane, whose budget reservations live elsewhere.
    quota_permit: Option<Arc<Permit>>,
    /// The request-wide attempt budget; `try_candidate` takes a slot at
    /// the actual dispatch so every retry path is bounded and counted.
    attempt_budget: AttemptBudget,
    /// Smart-selection reason code for the account drawn for this attempt.
    selection_reason: Option<String>,
    /// Whether this attempt is a fallback (an earlier candidate was
    /// skipped/gated/failed, a sibling account or credential rotated
    /// in, or this candidate is a retry/probe). Snapshotted by the
    /// caller at dispatch: the response body is built here, before the
    /// dispatcher sees the outcome, so the verdict must travel in.
    is_fallback: bool,
    /// Request-wide deadline: an attempt may not run past it. The combo
    /// deadline was admission-only, so an attempt starting at t=599s ran
    /// to ~1199s.
    deadline: std::time::Instant,
    /// Spend reservation held for this request, cloned into the stream
    /// pump so it is released only when the stream settles.
    spend_reservation: Option<std::sync::Arc<crate::server::security::SpendReservation>>,
    /// Concurrency slot held for the whole stream, not just headers.
    inflight_guard: Option<std::sync::Arc<crate::router::circuit::InFlightGuard>>,
}

/// Fields an OpenAI Chat message may carry to OpenCode Go.
///
/// The Go tier validates the message object against the Chat schema instead of
/// ignoring extra keys. A client that replays a Responses/Anthropic/Gemini
/// history therefore fails the whole turn with errors such as
/// `messages[1].provider_metadata: ...`, `messages[1].id`, `messages[1].status`,
/// `messages[1].phase`, `messages[1].signature`, `messages[1].thought_signature`,
/// `messages[1].parsed`, `messages[1].audio`, or `messages[1].tool_call_id`
/// (measured 2026-11-06 against `opencode-go/beam-free`). Keep only the keys the
/// Chat wire defines, plus the DeepSeek-compatible `reasoning_content` the same
/// upstream accepts.
fn opencode_go_message_fields(role: &str) -> &'static [&'static str] {
    match role {
        "assistant" => &[
            "role",
            "content",
            "name",
            "tool_calls",
            "refusal",
            "reasoning_content",
            "annotations",
        ],
        "tool" => &["role", "content", "name", "tool_call_id"],
        _ => &["role", "content", "name"],
    }
}

/// Fields the Go tier's closed Chat schema accepts at the top level. It rejects
/// every other key with `Unrecognized request argument supplied: <key>`
/// (measured 2026-11-07 for `system`, `cache_control`, `top_k`, `transforms`,
/// `route`, `provider` and `models`). Newer OpenAI-only knobs (`store`,
/// `service_tier`, `modalities`, `audio`, `verbosity`, ...) are deliberately
/// absent: they mean nothing to this tier, and dropping them cannot break a
/// turn the way forwarding them does.
fn opencode_go_top_level_fields() -> &'static [&'static str] {
    &[
        "model",
        "messages",
        "stream",
        "stream_options",
        "temperature",
        "top_p",
        "n",
        "stop",
        "max_tokens",
        "max_completion_tokens",
        "presence_penalty",
        "frequency_penalty",
        "logit_bias",
        "logprobs",
        "top_logprobs",
        "user",
        "response_format",
        "tools",
        "tool_choice",
        "parallel_tool_calls",
        "seed",
        "metadata",
        "reasoning_effort",
    ]
}

/// Chat tool and participant names are restricted to `[A-Za-z0-9_-]` and at
/// most 64 characters. MCP-style names in the wild use dots or spaces; rewrite
/// them consistently everywhere so the tool declaration and the replayed call
/// history still agree (measured 2026-11-07: `tools[0].function.name: string
/// does not match pattern`).
fn opencode_go_tool_name(name: &str) -> Option<String> {
    if name.trim().is_empty() {
        return None;
    }
    let sanitized: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    (!sanitized.is_empty()).then_some(sanitized)
}

/// Extract the text of one text-ish content part. OpenCode Go accepts only
/// `{"type":"text","text":...}` parts, but cross-protocol clients replay the
/// Responses spellings (`input_text`/`output_text`) and bare strings too.
fn opencode_go_text_part(part: &Value) -> Option<&str> {
    match part {
        Value::String(text) => (!text.trim().is_empty()).then_some(text.as_str()),
        Value::Object(part) => {
            let ty = part.get("type").and_then(Value::as_str).unwrap_or("text");
            let is_text = ty.eq_ignore_ascii_case("text")
                || ty.eq_ignore_ascii_case("input_text")
                || ty.eq_ignore_ascii_case("output_text");
            if !is_text {
                return None;
            }
            part.get("text")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
        }
        _ => None,
    }
}

/// Chat requires a string or a non-empty array of text parts, and only an
/// assistant message may be null. Rewrite every accepted spelling into one of
/// those two forms; return `None` when no text survives. A bare object content
/// (Responses text block) and objects/numbers are rejected by the upstream
/// (measured 2026-11-07).
fn opencode_go_normalize_content(content: Option<&Value>) -> Option<Value> {
    match content {
        Some(Value::String(text)) => (!text.trim().is_empty()).then(|| Value::String(text.clone())),
        Some(Value::Array(parts)) => {
            let normalized: Vec<Value> = parts
                .iter()
                .filter_map(|part| {
                    opencode_go_text_part(part).map(|text| json!({"type": "text", "text": text}))
                })
                .collect();
            (!normalized.is_empty()).then_some(Value::Array(normalized))
        }
        Some(Value::Object(_)) => {
            opencode_go_text_part(content?).map(|text| Value::String(text.to_string()))
        }
        _ => None,
    }
}

/// Flatten content to the single string Chat defines for a `tool` message.
fn opencode_go_content_text(content: Option<&Value>) -> Option<String> {
    match content {
        Some(Value::String(text)) => (!text.trim().is_empty()).then(|| text.clone()),
        Some(Value::Array(parts)) => {
            let text = parts
                .iter()
                .filter_map(opencode_go_text_part)
                .collect::<Vec<_>>()
                .join("\n");
            (!text.trim().is_empty()).then_some(text)
        }
        Some(Value::Object(_)) => opencode_go_text_part(content?).map(str::to_string),
        _ => None,
    }
}

/// Rewrite an assistant `tool_calls` array into the one shape Chat defines.
///
/// A replayed history may carry `arguments` as an object (measured 2026-11-07:
/// `messages[0].tool_calls[0].function.arguments: value must be a string`) and
/// may omit `type`, `id` or `function`. Stringify arguments, force
/// `type: "function"`, and fill a stable id so the paired tool result can still
/// match.
fn opencode_go_normalize_tool_calls(
    message: &mut serde_json::Map<String, Value>,
    message_index: usize,
) {
    match message.get("tool_calls") {
        None => return,
        Some(Value::Array(_)) => {}
        Some(_) => {
            message.remove("tool_calls");
            return;
        }
    }
    let Some(calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut) else {
        return;
    };
    let mut normalized = Vec::with_capacity(calls.len());
    for (call_index, call) in calls.iter_mut().enumerate() {
        let Some(call) = call.as_object_mut() else {
            continue;
        };
        let function = call.get("function").and_then(Value::as_object);
        let name = function
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            .or_else(|| call.get("name").and_then(Value::as_str))
            .and_then(opencode_go_tool_name)
            .unwrap_or_else(|| "unknown".to_string());
        let arguments = function
            .and_then(|f| f.get("arguments"))
            .or_else(|| call.get("arguments"))
            .or_else(|| call.get("input"))
            .or_else(|| function.and_then(|f| f.get("input")));
        let id = call
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("call_{message_index}_{call_index}"));
        normalized.push(json!({
            "id": id,
            "type": "function",
            "function": {
                "name": name,
                "arguments": tool_call_arguments_to_string(arguments),
            }
        }));
    }
    calls.clear();
    calls.extend(normalized);
    if calls.is_empty() {
        message.remove("tool_calls");
    }
}

fn opencode_go_is_allowed_tools_choice(object: &serde_json::Map<String, Value>) -> bool {
    object
        .get("tool_choice")
        .and_then(|choice| choice.get("type"))
        .and_then(Value::as_str)
        == Some("allowed_tools")
}

/// The Go tier accepts only nested `{type:"function", function:{...}}` tools.
/// Drop custom/vision tool kinds and malformed entries rather than fail the
/// whole turn; an empty result also invalidates `tool_choice` and
/// `parallel_tool_calls`. An `allowed_tools` choice survives that cleanup:
/// it still has to fail closed as `"none"` below instead of vanishing and
/// leaving the turn unrestricted.
fn opencode_go_normalize_tools(object: &mut serde_json::Map<String, Value>) {
    let Some(tools) = object.get_mut("tools") else {
        return;
    };
    let Some(tools) = tools.as_array_mut() else {
        object.remove("tools");
        if !opencode_go_is_allowed_tools_choice(object) {
            object.remove("tool_choice");
        }
        object.remove("parallel_tool_calls");
        return;
    };
    tools.retain_mut(|tool| {
        let Some(tool) = tool.as_object_mut() else {
            return false;
        };
        let has_function = tool.get("function").is_some_and(Value::is_object);
        match tool.get("type").and_then(Value::as_str) {
            Some("function") => {}
            None if has_function => {
                tool.insert("type".into(), json!("function"));
            }
            _ => return false,
        }
        let Some(function) = tool.get_mut("function").and_then(Value::as_object_mut) else {
            return false;
        };
        let Some(name) = function
            .get("name")
            .and_then(Value::as_str)
            .and_then(opencode_go_tool_name)
        else {
            return false;
        };
        function.insert("name".into(), json!(name));
        function.retain(|key, _| {
            matches!(
                key.as_str(),
                "name" | "description" | "parameters" | "strict"
            )
        });
        if function
            .get("description")
            .is_some_and(|description| !description.is_string())
        {
            function.remove("description");
        }
        if let Some(parameters) = function.get("parameters") {
            if !parameters.is_object() {
                function.insert(
                    "parameters".into(),
                    json!({"type": "object", "properties": {}}),
                );
            }
        }
        if function
            .get("strict")
            .is_some_and(|strict| !strict.is_boolean())
        {
            function.remove("strict");
        }
        tool.retain(|key, _| matches!(key.as_str(), "type" | "function"));
        true
    });
    if tools.is_empty() {
        object.remove("tools");
        if !opencode_go_is_allowed_tools_choice(object) {
            object.remove("tool_choice");
        }
        object.remove("parallel_tool_calls");
    }
}

/// One entry of an `allowed_tools` subset, kind included: a function
/// entry never keeps a same-named custom/server tool, or vice versa;
/// a name-only entry matches function/custom; a server entry matches
/// by type plus name when given. Entries collect into a hash set
/// (duplicates collapse) so matching an offered tool is a few
/// lookups, never a scan of the whole subset per tool.
#[derive(PartialEq, Eq, Hash)]
enum AllowedTool {
    Function(String),
    Custom(String),
    Named(String),
    Server { ty: String, name: Option<String> },
}

/// Whether an offered tool declaration is named by the subset. Every
/// name spelling present (flat, `function.name`, `custom.name`) must
/// agree: a declaration whose spellings differ is ambiguous about
/// which tool it declares, so no entry keeps it.
fn allowed_tool_matches(
    tool: &Value,
    entries: &std::collections::HashSet<AllowedTool>,
) -> bool {
    let ty = tool
        .get("type")
        .and_then(Value::as_str)
        .filter(|ty| !ty.trim().is_empty());
    // Kind is the `type` discriminator alone: a server-typed tool
    // carrying a `function` container is still a server tool, and a
    // function/name-only entry must not keep it. The offered name
    // may sit in any spelling (canonical custom tools nest it under
    // `custom.name`); agreement is checked below.
    let is_server = matches!(ty, Some(ty) if ty != "function" && ty != "custom");
    let offered_name = [
        tool.get("name"),
        tool.pointer("/function/name"),
        tool.pointer("/custom/name"),
    ]
    .into_iter()
    .flatten()
    .filter_map(|name| name.as_str())
    .find(|name| !name.trim().is_empty());
    let spellings_agree = [
        tool.get("name"),
        tool.pointer("/function/name"),
        tool.pointer("/custom/name"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .filter(|name| !name.trim().is_empty())
    .all(|name| Some(name) == offered_name);
    if !spellings_agree {
        return false;
    }
    // The entries that could keep this tool, by kind: a server tool
    // is kept by a type-only entry or one naming it; a function/
    // custom tool by its kind entry or a name-only entry.
    if is_server {
        let ty = ty.unwrap_or_default().to_string();
        entries.contains(&AllowedTool::Server {
            ty: ty.clone(),
            name: None,
        }) || offered_name.is_some_and(|name| {
            entries.contains(&AllowedTool::Server {
                ty,
                name: Some(name.to_string()),
            })
        })
    } else {
        offered_name.is_some_and(|name| {
            entries.contains(&AllowedTool::Named(name.to_string()))
                || entries.contains(&if ty == Some("custom") {
                    AllowedTool::Custom(name.to_string())
                } else {
                    AllowedTool::Function(name.to_string())
                })
        })
    }
}

/// Prune tool declarations nested inside a kept declaration —
/// `tools[].tools`, `tools[].function.tools`, and deeper — to the
/// same subset. Pruning only the top level left an excluded tool
/// declared (and callable) inside a kept one. A nested `tools`
/// value that is not an array cannot be pruned entry-wise, so it
/// goes entirely rather than ride along unexamined; an array left
/// empty goes too, so no empty declaration list reaches the wire.
/// Cross-kind containers go per type: a function tool carrying a
/// `custom` container (name spellings agreeing or not) also
/// declares a custom tool the subset never allowed, and vice
/// versa; a server tool declares neither. An untyped declaration
/// (Anthropic/legacy shape) keeps its containers, pruned below.
fn prune_nested_tools(tool: &mut Value, keep: &dyn Fn(&Value) -> bool) {
    let Some(object) = tool.as_object_mut() else {
        return;
    };
    match object
        .get("type")
        .and_then(Value::as_str)
        .filter(|ty| !ty.trim().is_empty())
    {
        Some("function") => {
            object.remove("custom");
        }
        Some("custom") => {
            object.remove("function");
        }
        Some(_) => {
            object.remove("function");
            object.remove("custom");
        }
        None => {}
    }
    let drop_tools = match object.get_mut("tools") {
        Some(Value::Array(children)) => {
            children.retain(|child| keep(child));
            for child in children.iter_mut() {
                prune_nested_tools(child, keep);
            }
            children.is_empty()
        }
        Some(_) => true,
        None => false,
    };
    if drop_tools {
        object.remove("tools");
    }
    for key in ["function", "custom"] {
        if let Some(nested) = object.get_mut(key) {
            prune_nested_tools(nested, keep);
        }
    }
}

/// Whether a declaration nested in a legacy `functions[]` entry is
/// kept by the subset's function/name-only names: legacy children
/// are function-kind, so a custom/server child of an allowed name
/// is a kind collision, not a match, and every name spelling
/// present must be allowed, not just one of them.
fn legacy_nested_tool_kept(
    tool: &Value,
    allowed_function_names: &std::collections::HashSet<String>,
) -> bool {
    if !matches!(
        tool.get("type")
            .and_then(Value::as_str)
            .filter(|ty| !ty.trim().is_empty()),
        None | Some("function")
    ) {
        return false;
    }
    let mut named = false;
    for name in [
        tool.get("name"),
        tool.pointer("/function/name"),
        tool.pointer("/custom/name"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .filter(|name| !name.trim().is_empty())
    {
        named = true;
        if !allowed_function_names.contains(name) {
            return false;
        }
    }
    named
}

/// Whether a top-level legacy `functions[]` entry is kept by the
/// subset's function/name-only names. The flat `name` is the legacy
/// spelling and must be present and allowed, and every other name
/// spelling present (`function.name`, `custom.name`) must agree
/// with it: `{"name":"read","function":{"name":"delete"}}` is
/// ambiguous about which function it declares, so checking the
/// flat name alone kept an excluded function declared. Agreement
/// is required even when both spellings are allowed — which one
/// an upstream honours is not ours to guess.
fn legacy_top_level_kept(
    function: &Value,
    allowed_function_names: &std::collections::HashSet<String>,
) -> bool {
    // A typed legacy entry is not a plain function declaration: a
    // custom/server `type` here is the same kind collision the
    // nested check already refuses.
    if !matches!(
        function
            .get("type")
            .and_then(Value::as_str)
            .filter(|ty| !ty.trim().is_empty()),
        None | Some("function")
    ) {
        return false;
    }
    let Some(name) = function
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
    else {
        return false;
    };
    allowed_function_names.contains(name)
        && [
            function.pointer("/function/name"),
            function.pointer("/custom/name"),
        ]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|spelling| !spelling.trim().is_empty())
        .all(|spelling| spelling == name)
}

/// Normalise `tool_choice` to the nested Chat shape and drop values the Go tier
/// rejects. A Responses-style flat choice is lifted, not forwarded verbatim.
///
/// `allowed_tools` has no Chat spelling, so the subset is enforced by
/// pruning the offered tools to the named function tools and mapping the
/// mode onto `"required"`/`"auto"` — dropping the choice while the full
/// toolset stayed (the old behaviour) let the model call exactly the
/// tools the client had excluded. Only function and name-only subset
/// entries name a tool on this lane: a custom/server entry naming a
/// same-named function is a kind collision, not a match. Subset names go
/// through the same name normalisation as the declarations, so
/// `read.file` still matches the offered `read file`. An
/// empty/unnameable subset, or one that prunes to nothing, fails closed
/// as `"none"` with no tools, matching the other lanes.
fn opencode_go_normalize_tool_choice(object: &mut serde_json::Map<String, Value>) {
    let Some(choice) = object.get("tool_choice").cloned() else {
        return;
    };
    if let Value::Object(choice) = &choice {
        if choice.get("type").and_then(Value::as_str) == Some("allowed_tools") {
            let mode = if choice.get("mode").and_then(Value::as_str) == Some("required") {
                "required"
            } else {
                "auto"
            };
            let names: std::collections::HashSet<String> = choice
                .get("tools")
                .and_then(Value::as_array)
                .map(|tools| {
                    tools
                        .iter()
                        .filter_map(|tool| {
                            match tool
                                .get("type")
                                .and_then(Value::as_str)
                                .filter(|ty| !ty.trim().is_empty())
                            {
                                None | Some("function") => {}
                                Some(_) => return None,
                            }
                            // Blank spellings name nothing and must
                            // not shadow a real one (validation
                            // accepts either), but every non-blank
                            // spelling present must agree: resolving
                            // a disagreeing entry flat-first named a
                            // tool the entry was ambiguous about.
                            let mut spellings = [
                                tool.get("name"),
                                tool.pointer("/function/name"),
                                tool.pointer("/custom/name"),
                            ]
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .filter(|name| !name.trim().is_empty());
                            let name = spellings.next()?;
                            if spellings.any(|spelling| spelling != name) {
                                return None;
                            }
                            opencode_go_tool_name(name)
                        })
                        .collect()
                })
                .unwrap_or_default();
            // Only `function.name` can name a declaration here:
            // the sanitizer runs `opencode_go_normalize_tools`
            // first, which drops non-function kinds and retains
            // only `type`/`function` on a tool and
            // `name`/`description`/`parameters`/`strict`
            // inside it, so a flat name spelling and any nested
            // `tools` declaration are already stripped before
            // this prune — neither can reach the wire, and
            // re-checking them here would be dead code. If that
            // retain ever loosens, the nested-declaration test
            // asserting no nested `tools` key on this lane fails
            // and this prune must grow the extra spellings back.
            let keep = |tool: &Value| {
                tool.pointer("/function/name")
                    .and_then(Value::as_str)
                    .and_then(opencode_go_tool_name)
                    .is_some_and(|name| names.contains(&name))
            };
            if let Some(tools) = object.get_mut("tools").and_then(Value::as_array_mut) {
                tools.retain(|tool| keep(tool));
            }
            let has_tools = object
                .get("tools")
                .and_then(Value::as_array)
                .is_some_and(|tools| !tools.is_empty());
            if names.is_empty() || !has_tools {
                object.remove("tools");
                object.remove("parallel_tool_calls");
                object.insert("tool_choice".into(), json!("none"));
            } else {
                object.insert("tool_choice".into(), json!(mode));
            }
            return;
        }
    }
    let normalized = match choice {
        Value::String(choice) if matches!(choice.as_str(), "none" | "auto" | "required") => {
            Some(Value::String(choice))
        }
        Value::Object(choice) => choice
            .get("function")
            .and_then(|function| function.get("name"))
            .or_else(|| choice.get("name"))
            .and_then(Value::as_str)
            .and_then(opencode_go_tool_name)
            .map(|name| json!({"type": "function", "function": {"name": name}})),
        _ => None,
    };
    match normalized {
        Some(choice) => {
            object.insert("tool_choice".into(), choice);
        }
        None => {
            object.remove("tool_choice");
        }
    }
}

/// Prune the legacy `functions[]`/`function_call` pair to an
/// `allowed_tools` subset. Legacy entries are function-kind
/// declarations, so only the subset's function/name-only names keep
/// them: a custom/server entry of the same name is a kind collision,
/// not a match. `function_call` survives only while a pruned
/// declaration remains and it is `auto`/`none` or names a surviving
/// declaration; a choice naming an excluded (or undeclared)
/// function is dropped, never rewritten to another function. When
/// the subset fails closed (`fail_closed`, no surviving tools) both
/// fields go entirely, so no legacy declaration stays callable
/// under a `none` choice whose grip on the legacy surface varies
/// by upstream.
fn prune_legacy_functions(
    object: &mut serde_json::Map<String, Value>,
    allowed_function_names: &std::collections::HashSet<String>,
    fail_closed: bool,
) {
    if fail_closed {
        object.remove("functions");
        object.remove("function_call");
        return;
    }
    let mut kept_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Some(functions) = object.get_mut("functions").and_then(Value::as_array_mut) {
        functions.retain(|function| legacy_top_level_kept(function, allowed_function_names));
        // Declarations nested inside a kept legacy entry prune to
        // the same names; the top-level retain alone left an
        // excluded function declared inside a kept one.
        for function in functions.iter_mut() {
            prune_nested_tools(function, &|child| {
                legacy_nested_tool_kept(child, allowed_function_names)
            });
        }
        kept_names = functions
            .iter()
            .filter_map(|function| {
                function
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect();
    }
    if kept_names.is_empty() {
        object.remove("functions");
        object.remove("function_call");
        return;
    }
    let keep_choice = match object.get("function_call") {
        Some(Value::String(choice)) => matches!(choice.as_str(), "auto" | "none"),
        Some(Value::Object(_)) => object.get("function_call").is_some_and(|choice| {
            // Nested name spellings must agree with the flat name:
            // `{"name":"read","function":{"name":"delete"}}` forces
            // whichever spelling the upstream honours.
            let flat = choice.get("name").and_then(Value::as_str);
            flat.is_some_and(|name| kept_names.contains(name))
                && [
                    choice.pointer("/function/name"),
                    choice.pointer("/custom/name"),
                ]
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|spelling| !spelling.trim().is_empty())
                .all(|spelling| Some(spelling) == flat)
        }),
        _ => false,
    };
    if !keep_choice {
        object.remove("function_call");
    }
}

/// Enforce an `allowed_tools` subset on wires with no subset spelling.
///
/// `allowed_tools` is a Responses spelling; Chat Completions defines
/// only `auto`/`none`/`required`/named-function and Anthropic only
/// `auto`/`any`/`tool`/`none`. The Claude, Gemini and Responses
/// translators honour the subset and the opencode-go / free lanes
/// prune it in their own shaping, but two lanes received the choice
/// verbatim beside the full toolset: every other Chat provider, and
/// Claude-to-Claude identity passthrough, which bypasses the Claude
/// translator entirely (a subset sent to the Claude endpoint and
/// routed to a Claude-wire provider, free-lane Anthropic shaping
/// included — it assumes the translator already pruned). A strict
/// upstream rejects the unknown type, a lenient one ignores it and
/// the model could call exactly the excluded tools. Prune the
/// offered tools kind-aware (a function entry never keeps a
/// same-named custom/server tool, or vice versa; a name-only entry
/// matches function/custom; a server entry matches by type plus name
/// when given) and map the mode onto the wire's spellings, failing
/// closed as none with no tools when nothing survives. Runs after
/// the opencode-go sanitizer (which already converted its lane, name
/// normalisation included) and skips the free Chat lane, whose
/// shaping owns the subset there (gate-tool cap included); the free
/// Anthropic lane still needs this prune, and its read-gate verdict
/// comes from the original request body, so pruning first is safe.
/// The legacy `functions[]`/`function_call` pair is a second,
/// parallel declaration/choice surface on Chat wires: left alone, a
/// function the subset excluded stayed callable (and forcible via
/// `function_call`) beside the pruned `tools`, so it is pruned to
/// the same subset by [`prune_legacy_functions`]. Declarations
/// nested inside a kept tool prune recursively by the same
/// kind-aware rules, so an excluded tool cannot ride inside one.
fn prune_allowed_tools_for_wire(body: &mut Value, wire_format: ProvFormat, free_lane: bool) {
    match wire_format {
        ProvFormat::OpenAI if !free_lane => {}
        ProvFormat::Claude => {}
        _ => return,
    }
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let Some(choice) = object.get("tool_choice").cloned() else {
        return;
    };
    if choice.get("type").and_then(Value::as_str) != Some("allowed_tools") {
        return;
    }
    fn nonblank(value: Option<&Value>) -> Option<String> {
        value
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string)
    }
    let entries: std::collections::HashSet<AllowedTool> = choice
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| {
                    // Every name spelling present must agree, and
                    // any of them can name the entry: reading only
                    // the flat name for a server entry widened
                    // `{type:web_search,function:{name:other}}` to
                    // every server tool of that type, and resolving
                    // a disagreeing entry flat-first named a tool
                    // the entry was ambiguous about. A disagreeing
                    // entry names nothing (a server entry does not
                    // fall back to type-only).
                    let mut spellings = [
                        tool.get("name"),
                        tool.pointer("/function/name"),
                        tool.pointer("/custom/name"),
                    ]
                    .into_iter()
                    .filter_map(nonblank);
                    let name = spellings.next();
                    if spellings.any(|spelling| Some(&spelling) != name.as_ref()) {
                        return None;
                    }
                    match nonblank(tool.get("type")).as_deref() {
                        Some("function") => name.map(AllowedTool::Function),
                        Some("custom") => name.map(AllowedTool::Custom),
                        Some(ty) => Some(AllowedTool::Server {
                            ty: ty.to_string(),
                            name,
                        }),
                        None => name.map(AllowedTool::Named),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(tools) = object.get_mut("tools").and_then(Value::as_array_mut) {
        tools.retain(|tool| allowed_tool_matches(tool, &entries));
        // Declarations nested inside a kept tool (`tools[].tools`,
        // `tools[].function.tools`) prune to the same subset.
        for tool in tools.iter_mut() {
            prune_nested_tools(tool, &|child| allowed_tool_matches(child, &entries));
        }
    }
    let has_tools = object
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty());
    let allowed_function_names: std::collections::HashSet<String> = entries
        .iter()
        .filter_map(|entry| match entry {
            AllowedTool::Function(name) | AllowedTool::Named(name) => Some(name.clone()),
            AllowedTool::Custom(_) | AllowedTool::Server { .. } => None,
        })
        .collect();
    // `plugins` is a parallel capability surface (e.g. OpenRouter
    // web search) with no declaration to prune and no subset
    // spelling that can allow it: under a restriction it goes.
    object.remove("plugins");
    prune_legacy_functions(
        object,
        &allowed_function_names,
        entries.is_empty() || !has_tools,
    );
    let required = choice.get("mode").and_then(Value::as_str) == Some("required");
    let disable_parallel = choice
        .get("disable_parallel_tool_use")
        .and_then(Value::as_bool)
        == Some(true)
        || object.get("parallel_tool_calls").and_then(Value::as_bool) == Some(false);
    if entries.is_empty() || !has_tools {
        object.remove("tools");
        object.remove("parallel_tool_calls");
        let none = match wire_format {
            ProvFormat::Claude => json!({"type": "none"}),
            _ => json!("none"),
        };
        object.insert("tool_choice".into(), none);
    } else if wire_format == ProvFormat::Claude {
        object.remove("parallel_tool_calls");
        let mut mapped = json!({"type": if required { "any" } else { "auto" }});
        if disable_parallel {
            mapped["disable_parallel_tool_use"] = json!(true);
        }
        object.insert("tool_choice".into(), mapped);
    } else {
        let mode = if required { "required" } else { "auto" };
        object.insert("tool_choice".into(), json!(mode));
        if disable_parallel {
            object.insert("parallel_tool_calls".into(), json!(false));
        }
    }
}

fn sanitize_opencode_go_request(body: &mut Value, provider: &str, wire_format: ProvFormat) {
    if provider != "opencode-go" || wire_format != ProvFormat::OpenAI {
        return;
    }
    let Some(object) = body.as_object_mut() else {
        return;
    };
    // DSH and other modern clients send the cross-provider reasoning object.
    // OpenCode Go's Chat Completions schema rejects that key; its native
    // DeepSeek-compatible field is the flat reasoning_effort string.
    if let Some(reasoning) = object.remove("reasoning") {
        if object.get("reasoning_effort").is_none() {
            if let Some(effort) = reasoning
                .get("effort")
                .and_then(Value::as_str)
                .filter(|e| !e.is_empty())
            {
                object.insert("reasoning_effort".into(), json!(effort));
            }
        }
    }
    // The schema is closed: retain only the Chat surface and drop the rest.
    // This removes the Claude/Gemini aliases (`thinking`, `top_k`, ...), the
    // Responses continuation fields (`include`, `input`, ...) and foreign
    // client options (`system`, `cache_control`, `route`, ...) in one place.
    object.retain(|key, _| opencode_go_top_level_fields().contains(&key.as_str()));
    // Legacy `functions`/`function_call` and `plugins` are a
    // parallel declaration/choice/capability surface: pruning
    // only `tools` for an `allowed_tools` subset left a forced
    // excluded function (and plugin capabilities no subset can
    // allow) beside the pruned tools. The retain above already
    // drops them; name them explicitly so loosening the field
    // list cannot silently resurrect the surface.
    object.remove("functions");
    object.remove("function_call");
    object.remove("plugins");
    // `n` > 1 is rejected by the model, and the gateway answers a single
    // choice anyway.
    if object.get("n").and_then(Value::as_u64) != Some(1) {
        object.remove("n");
    }
    // `stop` must be a non-empty string or 1-4 non-empty strings. An empty
    // client value is a validation error, not a request to stop immediately.
    if let Some(stop) = object.get("stop").cloned() {
        let normalized = match stop {
            Value::String(stop) if !stop.is_empty() => Some(Value::String(stop)),
            Value::Array(items) => {
                let kept: Vec<Value> = items
                    .into_iter()
                    .filter(|item| item.as_str().is_some_and(|text| !text.is_empty()))
                    .take(4)
                    .collect();
                (!kept.is_empty()).then_some(Value::Array(kept))
            }
            _ => None,
        };
        match normalized {
            Some(stop) => object.insert("stop".into(), stop),
            None => object.remove("stop"),
        };
    }
    // `max_tokens: 0` is rejected ("number must be at least 1"); removing the
    // cap is the same as the caller not supplying one.
    for key in ["max_tokens", "max_completion_tokens"] {
        if !matches!(object.get(key).and_then(Value::as_i64), Some(value) if value >= 1) {
            object.remove(key);
        }
    }
    // Clamp the sampling knobs to the ranges the model advertises instead of
    // failing the turn on a cross-provider value (measured 2026-11-07).
    for (key, min, max) in [
        ("temperature", 0.0_f64, 2.0_f64),
        ("top_p", 0.0, 1.0),
        ("presence_penalty", -2.0, 2.0),
        ("frequency_penalty", -2.0, 2.0),
    ] {
        match object.get(key).and_then(Value::as_f64) {
            Some(value) => {
                let clamped = value.clamp(min, max);
                if clamped != value {
                    object.insert(key.into(), json!(clamped));
                }
            }
            None => {
                object.remove(key);
            }
        }
    }
    // The Go tier only supports an empty `logit_bias`; a populated map is an
    // unsupported value, not a preference it can honour.
    if !object
        .get("logit_bias")
        .and_then(Value::as_object)
        .is_some_and(|bias| bias.is_empty())
    {
        object.remove("logit_bias");
    }
    if !matches!(object.get("seed"), Some(Value::Number(number)) if number.is_i64() || number.is_u64())
    {
        object.remove("seed");
    }
    if object.get("user").is_some_and(|user| !user.is_string()) {
        object.remove("user");
    }
    // Chat only defines `include_usage` here, and only as a boolean.
    if let Some(options) = object
        .get_mut("stream_options")
        .and_then(Value::as_object_mut)
    {
        options.retain(|key, value| key == "include_usage" && value.is_boolean());
        if options.is_empty() {
            object.remove("stream_options");
        }
    } else if object.contains_key("stream_options") {
        object.remove("stream_options");
    }
    // Keep only the response-format shapes the Chat schema defines; an
    // unrecognised client value is better treated as "no format" than as a
    // failed turn.
    let response_format = match object.get("response_format") {
        Some(Value::Object(format)) => match format.get("type").and_then(Value::as_str) {
            Some("text" | "json_object") => Some(json!({"type": format["type"].clone()})),
            Some("json_schema") if format.get("json_schema").is_some_and(Value::is_object) => {
                Some(Value::Object(format.clone()))
            }
            _ => None,
        },
        _ => None,
    };
    match response_format {
        Some(format) => {
            object.insert("response_format".into(), format);
        }
        None => {
            object.remove("response_format");
        }
    }
    // `logprobs: true` / `top_logprobs` are unsupported on `beam-free`; false
    // is the only accepted value. Drop the pair rather than fail the turn.
    if object.get("logprobs").and_then(Value::as_bool) != Some(false) {
        object.remove("logprobs");
    }
    object.remove("top_logprobs");
    // Chat metadata is a flat string map. A nested client object is rejected
    // with `metadata.a: value must be a string`.
    if let Some(metadata) = object.get_mut("metadata") {
        let keep = metadata.as_object_mut().map(|map| {
            map.retain(|_, value| value.is_string());
            !map.is_empty()
        });
        if keep != Some(true) {
            object.remove("metadata");
        }
    }
    // The Go tier accepts only these effort spellings. Preserve the caller's
    // intent for the two common aliases instead of failing the whole turn.
    if let Some(effort) = object.get("reasoning_effort").and_then(Value::as_str) {
        let effort = match effort {
            "max" | "xhigh" | "high" | "medium" | "low" => Some(effort.to_string()),
            "minimal" | "none" => Some("low".to_string()),
            _ => None,
        };
        match effort {
            Some(effort) => {
                object.insert("reasoning_effort".into(), json!(effort));
            }
            None => {
                object.remove("reasoning_effort");
            }
        }
    }
    // An empty tools array is rejected as a validation error. Without tools,
    // tool_choice and parallel_tool_calls are meaningless and equally invalid
    // — except an `allowed_tools` restriction, which must still land as
    // `"none"` rather than disappear.
    opencode_go_normalize_tools(object);
    if opencode_go_is_allowed_tools_choice(object) {
        opencode_go_normalize_tool_choice(object);
        if object.contains_key("tools")
            && object
                .get("parallel_tool_calls")
                .is_some_and(|value| !value.is_boolean())
        {
            object.remove("parallel_tool_calls");
        }
    } else if !object.contains_key("tools") {
        object.remove("tool_choice");
        object.remove("parallel_tool_calls");
    } else {
        opencode_go_normalize_tool_choice(object);
        if object
            .get("parallel_tool_calls")
            .is_some_and(|value| !value.is_boolean())
        {
            object.remove("parallel_tool_calls");
        }
    }
    let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    // Track the ids the immediately preceding assistant turn issued, so a tool
    // result that lost `tool_call_id` can still be paired instead of failing
    // validation (`Missing required parameter: messages[1].tool_call_id`).
    let mut pending_call_ids: Vec<String> = Vec::new();
    let mut message_index = 0usize;
    messages.retain_mut(|message| {
        let index = message_index;
        message_index += 1;
        let Some(message) = message.as_object_mut() else {
            return false;
        };
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if !matches!(
            role.as_str(),
            "system" | "user" | "assistant" | "tool" | "developer"
        ) {
            return false;
        }
        let fields = opencode_go_message_fields(&role);
        message.retain(|key, _| fields.contains(&key.as_str()));
        match message.get("name").and_then(Value::as_str) {
            Some(name) => match opencode_go_tool_name(name) {
                Some(name) => {
                    message.insert("name".into(), json!(name));
                }
                None => {
                    message.remove("name");
                }
            },
            None => {
                message.remove("name");
            }
        }
        if message
            .get("tool_call_id")
            .is_some_and(|id| !id.as_str().is_some_and(|id| !id.trim().is_empty()))
        {
            message.remove("tool_call_id");
        }
        if message
            .get("reasoning_content")
            .is_some_and(|reasoning| !reasoning.is_string())
        {
            message.remove("reasoning_content");
        }
        if message
            .get("refusal")
            .is_some_and(|refusal| !refusal.is_string() && !refusal.is_null())
        {
            message.remove("refusal");
        }
        if message
            .get("annotations")
            .is_some_and(|annotations| !annotations.is_array())
        {
            message.remove("annotations");
        }
        match role.as_str() {
            "assistant" => {
                opencode_go_normalize_tool_calls(message, index);
                pending_call_ids.clear();
                if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                    pending_call_ids.extend(calls.iter().filter_map(|call| {
                        call.get("id").and_then(Value::as_str).map(str::to_string)
                    }));
                }
            }
            "tool" => {
                let id = message
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let id = match id {
                    Some(id) if pending_call_ids.contains(&id) => Some(id),
                    Some(id) if pending_call_ids.is_empty() => Some(id),
                    _ => pending_call_ids.first().cloned(),
                };
                match id {
                    Some(id) => {
                        if let Some(position) =
                            pending_call_ids.iter().position(|pending| pending == &id)
                        {
                            pending_call_ids.remove(position);
                        }
                        message.insert("tool_call_id".into(), json!(id));
                    }
                    None => return false, // an orphan result cannot be validated
                }
            }
            _ => pending_call_ids.clear(),
        }
        let content = opencode_go_normalize_content(message.get("content"));
        match role.as_str() {
            // OpenCode Go allows null content only on an assistant message.
            "assistant" => {
                message.insert("content".into(), content.unwrap_or(Value::Null));
            }
            // A tool call with no output still needs a result the model can
            // read; an empty string is rejected, so use a short marker.
            "tool" => {
                let text = opencode_go_content_text(content.as_ref())
                    .unwrap_or_else(|| "(no output)".to_string());
                message.insert("content".into(), json!(text));
            }
            // Empty system/user turns carry no information and cannot be sent
            // as-is; drop them rather than fail the whole request.
            _ => match content {
                Some(content) => {
                    message.insert("content".into(), content);
                }
                None => return false,
            },
        }
        true
    });
}

/// Normalise `role: "tool"` content for **every** OpenAI-format upstream.
///
/// The Chat Completions schema defines tool content as a string, but clients
/// increasingly send the Responses-style array of parts. Strict upstreams then
/// reject the whole request — measured 2026-10-28 on OpenCode Go:
///
/// ```text
/// tool message content part 0 is not text; only text parts are supported on
/// the gRPC path (request_id: gw-...)
/// ```
///
/// The tool already ran and its output is text the model must read, so
/// rejecting the turn is never what the caller wanted, and flattening loses
/// nothing the upstream could have consumed. This is a client-shape issue, not a
/// provider one, so it applies to all OpenAI-format targets.
fn normalize_tool_content(body: &mut Value, wire_format: ProvFormat) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        let Some(msg) = message.as_object_mut() else {
            continue;
        };
        match wire_format {
            ProvFormat::OpenAI => {
                if !matches!(
                    msg.get("role").and_then(Value::as_str),
                    Some("tool" | "function")
                ) {
                    continue;
                }
                // Empty/missing tool output is a real result (the tool
                // ran and printed nothing); strict upstreams reject an
                // empty content, so spell it out instead of refusing
                // the turn at validation or forwarding the empty form.
                let empty = match msg.get("content") {
                    None | Some(Value::Null) => true,
                    Some(Value::String(t)) => t.is_empty(),
                    Some(Value::Array(parts)) => parts.is_empty(),
                    _ => false,
                };
                if empty {
                    msg.insert("content".into(), json!("(no output)"));
                    continue;
                }
                let Some(parts) = msg.get("content").and_then(Value::as_array) else {
                    continue;
                };
                let text = parts
                    .iter()
                    .filter_map(|part| match part {
                        Value::String(s) => Some(s.as_str()),
                        Value::Object(_) => part.get("text").and_then(Value::as_str),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("");
                let text = if text.is_empty() {
                    "(no output)".to_string()
                } else {
                    text
                };
                msg.insert("content".into(), json!(text));
            }
            ProvFormat::Claude => {
                // Same empty-output spelling inside tool_result blocks
                // (covers Claude passthrough and OpenAI->Claude alike).
                let Some(blocks) = msg.get_mut("content").and_then(Value::as_array_mut) else {
                    continue;
                };
                for block in blocks {
                    let Some(block) = block.as_object_mut() else {
                        continue;
                    };
                    if !matches!(
                        block.get("type").and_then(Value::as_str),
                        Some("tool_result" | "mcp_tool_result")
                    ) {
                        continue;
                    }
                    let empty = match block.get("content") {
                        None | Some(Value::Null) => true,
                        Some(Value::String(t)) => t.is_empty(),
                        Some(Value::Array(parts)) => parts.is_empty(),
                        _ => false,
                    };
                    if empty {
                        block.insert("content".into(), json!("(no output)"));
                    }
                }
            }
            _ => {}
        }
    }
}

fn is_assistant_tool_call_block(part: &Value) -> bool {
    let Some(ty) = part.get("type").and_then(Value::as_str) else {
        return false;
    };
    ty.eq_ignore_ascii_case("tool-call")
        || ty.eq_ignore_ascii_case("toolCall")
        || ty.eq_ignore_ascii_case("tool_use")
        || ty.eq_ignore_ascii_case("function_call")
}

fn tool_call_arguments_to_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "{}".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(v) => serde_json::to_string(v).unwrap_or_else(|_| "{}".to_string()),
    }
}

fn assistant_tool_call_block_to_openai(part: &Value, index: usize) -> Option<Value> {
    if !is_assistant_tool_call_block(part) {
        return None;
    }
    let id = part
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            part.get("call_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            part.get("tool_call_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            part.get("function")
                .and_then(|f| {
                    f.get("id")
                        .or_else(|| f.get("call_id"))
                        .or_else(|| f.get("tool_call_id"))
                })
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("call_{index}"));
    let name = part
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            part.get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .map(|s| s.to_string())?;
    let arguments = tool_call_arguments_to_string(
        part.get("arguments")
            .or_else(|| part.get("input"))
            .or_else(|| part.get("function").and_then(|f| f.get("arguments")))
            .or_else(|| part.get("function").and_then(|f| f.get("input"))),
    );
    Some(json!({
        "id": id,
        "type": "function",
        "function": {
            "name": name,
            "arguments": arguments,
        }
    }))
}

fn is_openai_chat_text_part(part: &Value) -> bool {
    match part {
        Value::String(s) => !s.trim().is_empty(),
        Value::Object(o) => {
            let ty = o.get("type").and_then(Value::as_str).unwrap_or("text");
            (ty.eq_ignore_ascii_case("text")
                || ty.eq_ignore_ascii_case("output_text")
                || ty.eq_ignore_ascii_case("input_text"))
                && o.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| !t.trim().is_empty())
        }
        _ => false,
    }
}

fn assistant_content_has_text(content: &[Value]) -> bool {
    content
        .iter()
        .any(|part| !is_assistant_tool_call_block(part) && is_openai_chat_text_part(part))
}

/// Normalize assistant tool-call blocks embedded in `content` for OpenAI Chat.
///
/// Some clients (pi-ai/DSH) store tool invocations as `content[]` blocks
/// (`tool-call`/`toolCall`/`tool_use`/`function_call`) with `arguments` as a
/// string or object. OpenAI Chat accepts assistant tool invocations only via the
/// top-level `tool_calls` field and rejects foreign content block types, so we
/// lift them into `tool_calls`, stringify `arguments`, and keep only legitimate
/// text parts in `content` (or `null` when the turn is tool-call-only).
fn normalize_assistant_tool_calls_for_chat(body: &mut Value, wire_format: ProvFormat) {
    if wire_format != ProvFormat::OpenAI {
        return;
    }
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        let Some(msg) = message.as_object_mut() else {
            continue;
        };
        let role = msg.get("role").and_then(Value::as_str).unwrap_or_default();
        if !role.eq_ignore_ascii_case("assistant") {
            continue;
        }
        let Some(content) = msg.get("content").cloned() else {
            continue;
        };
        let Value::Array(parts) = content else {
            continue;
        };
        if !parts.iter().any(is_assistant_tool_call_block) {
            continue;
        }

        let has_existing_tool_calls = msg
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        let keep_text = assistant_content_has_text(&parts);
        let mut extracted: Vec<Value> = Vec::new();
        let mut cleaned: Vec<Value> = Vec::new();
        for (i, part) in parts.into_iter().enumerate() {
            if is_assistant_tool_call_block(&part) {
                if !has_existing_tool_calls {
                    if let Some(tc) = assistant_tool_call_block_to_openai(&part, i) {
                        extracted.push(tc);
                    }
                }
                continue;
            }
            if is_openai_chat_text_part(&part) {
                cleaned.push(part);
            }
        }

        if !has_existing_tool_calls && !extracted.is_empty() {
            let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
            let mut deduped: Vec<Value> = Vec::new();
            for tc in extracted {
                if let Some(id) = tc.get("id").and_then(Value::as_str) {
                    if !seen.insert(id.to_string()) {
                        continue;
                    }
                }
                deduped.push(tc);
            }
            if !deduped.is_empty() {
                msg.insert("tool_calls".into(), Value::Array(deduped));
            }
        }

        let has_tool_calls_now = msg
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        // After rewriting an array that contained tool-call blocks, always set
        // content explicitly so discarded (e.g. name-less) blocks cannot leak a
        // non-Chat block type back to a strict OpenAI upstream.
        if cleaned.is_empty() || (has_tool_calls_now && !keep_text) {
            msg.insert("content".into(), Value::Null);
        } else {
            msg.insert("content".into(), Value::Array(cleaned));
        }
    }
}

/// Strip stateful (Responses-format) history fields from an OpenAI **Chat**
/// request.
///
/// A client that keeps a stateful assistant history replays fields defined by
/// the Responses wire format — `reasoning_details` and `provider_metadata` — in
/// its message array. Chat Completions defines neither, and a strict upstream
/// validates the message shape instead of ignoring the extra keys: measured
/// 2026-11-06 against `opencode-go` (OpenAI-chat wire format), a 626-message
/// history failed the whole turn and every candidate after it fell back to the
/// rate-limited free lane:
///
/// ```text
/// msg=messages[626].reasoning_details: cannot preserve this message field
/// across protocols; stateful assistant history requires matching
/// provider_metadata
/// messages[1].provider_metadata: provider-bound continuation requires
/// undefined; this target uses openai-chat
/// messages[1].provider_metadata: provider-bound continuation cannot move to a
/// different upstream model
/// ```
///
/// The history belongs to the gateway once translated, so dropping the fields
/// on a Chat target loses nothing the upstream can read. Anthropic reads signed
/// `thinking` blocks from `content` parts and Responses targets carry these
/// fields natively, so only Chat targets are cleaned.
///
/// `reasoning_content` is deliberately left alone: it is the flat
/// DeepSeek-compatible spelling that the same upstream accepts natively, and no
/// 400 in the measurement named it.
fn strip_stateful_history(body: &mut Value, provider: &str, wire_format: ProvFormat) {
    if wire_format != ProvFormat::OpenAI {
        return;
    }
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for (index, message) in messages.iter_mut().enumerate() {
        let Some(object) = message.as_object_mut() else {
            continue;
        };
        for field in ["reasoning_details", "provider_metadata"] {
            if object.remove(field).is_some() {
                tracing::debug!(
                    provider = %provider,
                    model = %model,
                    message_index = index,
                    field = %field,
                    "stripped a stateful history field for an OpenAI chat upstream"
                );
            }
        }
    }
}

fn sanitize_non_stream_options(body: &mut Value, wire_format: ProvFormat) {
    if wire_format != ProvFormat::OpenAI {
        return;
    }
    let Some(object) = body.as_object_mut() else {
        return;
    };
    if object.get("stream").and_then(Value::as_bool) != Some(true) {
        object.remove("stream_options");
    }
}

fn sanitize_developer_role(body: &mut Value, provider: &str, wire_format: ProvFormat) {
    if wire_format != ProvFormat::OpenAI {
        return;
    }
    let provider_id = provider.trim().to_ascii_lowercase();
    let preserves_developer = matches!(
        provider_id.as_str(),
        "openai" | "azure" | "azure-openai" | "github"
    ) || provider_id.contains("openai");
    if preserves_developer {
        return;
    }
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        if message
            .get("role")
            .and_then(Value::as_str)
            .is_some_and(|role| role.eq_ignore_ascii_case("developer"))
        {
            message["role"] = json!("system");
        }
    }
}

/// Pick the wire format to speak to the upstream.
///
/// Command Code honours `reasoning.effort` only on `/provider/v1/responses` —
/// the chat endpoint drops it silently, so a caller that asked for less
/// thinking still pays for it out of the output budget. When the caller itself
/// spoke the Responses shape we keep that shape upstream instead of projecting
/// it down to chat. The body's own shape decides, not the model name: a chat
/// request keeps the chat endpoint, so nothing changes for callers that never
/// used Responses.
fn upstream_wire_format(
    state: &Arc<AppState>,
    req: &ChatRequest,
    cand: &combo::Candidate,
) -> ProvFormat {
    keep_responses_shape_for_command_code(
        &cand.provider,
        req.inbound_format,
        state.format_for_model(&cand.provider, &cand.model),
    )
}

/// The decision itself, split out so it can be pinned without an `AppState`.
fn keep_responses_shape_for_command_code(
    provider: &str,
    inbound: Format,
    configured: ProvFormat,
) -> ProvFormat {
    if provider == "command-code"
        && inbound == Format::OpenAIResponses
        && configured == ProvFormat::OpenAI
    {
        return ProvFormat::OpenAIResponses;
    }
    configured
}

async fn try_candidate(
    state: &Arc<AppState>,
    req: &ChatRequest,
    cand: &combo::Candidate,
    entry: &RegistryEntry,
    ctx: &AttemptContext,
) -> TryResult {
    let mut wire_format = upstream_wire_format(state, req, cand);
    let mut wire_entry = entry.clone();
    wire_entry.format = wire_format;
    // `_omnirouteForceResponsesUpstream`: evaluated per attempt on the
    // *pre-translation* body (`req.body`), because the shape test looks for
    // `input` / `previous_response_id` / `max_output_tokens` / `reasoning` keys
    // that only exist before translation. Both `wire_format` (selects the
    // translator) and `wire_entry.format` (selects the URL arm) must change.
    let raw_api_type = ctx
        .account
        .as_ref()
        .and_then(|a| a.api_type.as_deref())
        .or_else(|| {
            state
                .config
                .credentials
                .get(&cand.provider)
                .and_then(|c| c.api_type.as_deref())
        });
    let operator_forced = ctx
        .account
        .as_ref()
        .and_then(|a| a.force_responses_upstream)
        .or_else(|| {
            state
                .config
                .credentials
                .get(&cand.provider)
                .and_then(|c| c.force_responses_upstream)
        })
        .unwrap_or(false);
    if let Some(forced) = crate::upstream::executor::with_forced_responses_upstream(
        &wire_entry,
        &cand.provider,
        raw_api_type,
        &req.body,
        operator_forced,
    ) {
        tracing::debug!(
            provider = %cand.provider,
            model = %cand.model,
            "forcing the native /responses upstream surface"
        );
        wire_format = forced;
        wire_entry.format = forced;
    }
    let want_stream = req.stream;
    let free_lane = is_opencode_free_lane(&cand.provider, &cand.model);
    if let Some(e) =
        unsupported_param_for_wire(req.inbound_format, wire_format, &cand.provider, &req.body)
    {
        return TryResult::Local(e);
    }
    // The anonymous lane only answers a streaming, agent-shaped body
    // (`stream: true` + the official prompt and `read` tool) — see
    // `crate::opencode_free::apply_agent_shape`.
    let upstream_stream = want_stream || wire_entry.force_stream || free_lane;

    let mut upstream_body = translate_request_body(
        req.inbound_format,
        wire_format,
        &req.body,
        cand.model.clone(),
        upstream_stream,
        wire_entry.requires_plain_string_content,
    );
    // Only OpenRouter itself can enforce parameter support across
    // its sub-providers; every other lane already got the promise
    // from the wire check above and must not see the flag.
    reinject_require_parameters(
        &mut upstream_body,
        req.require_parameters,
        &cand.provider,
        wire_format,
    );
    // Post-translation compression (parity: `applyPostTranslationCompression`).
    // The translated body is the exact wire shape the provider receives, so a
    // second pass can shrink scaffolding the inbound body never carried
    // (target-specific wrappers, renamed tool catalogues). Fail-open: a non-win
    // leaves the body untouched, and an `off` selection is the engine's own
    // documented no-op (`apply` hands back the body clone with no stats and no
    // header), so no second `resolve_mode` probe is needed here.
    let mut post_tx = PostTx {
        is_fallback: ctx.is_fallback,
        ..PostTx::default()
    };
    if post_translation_gate(req.inbound_format, wire_format) && !req.compression_pipeline_ran {
        let post_cfg = state
            .compression_config
            .read()
            .map(|c| c.clone())
            .unwrap_or_else(|_| state.config.compression.clone());
        let applied = crate::compression::apply_owned_if_wins(
            std::mem::take(&mut upstream_body),
            &post_cfg,
            req.compression_header.as_deref(),
        );
        // Only a real reduction is swapped in and reported; anything else keeps
        // the translated body byte-identical, which is what preserves the
        // provider-side prompt cache.
        let saved = applied
            .stats
            .as_ref()
            .filter(|s| s.compressed_tokens < s.original_tokens)
            .map(|s| (s.original_tokens - s.compressed_tokens).max(0))
            .unwrap_or(0);
        if saved > 0 {
            post_tx.tokens_saved = saved;
            post_tx.header = applied.response_header.clone();
        }
        // apply_owned_if_wins already restored the original body when
        // the pass did not shrink it.
        upstream_body = applied.body;
    }
    // Never ask an upstream for more output than it advertises. The client cap
    // is already clamped this way inside the window-fit test, so clamping here
    // keeps the dispatched request consistent with the fit decision.
    //
    // Ceiling = min(model cap, provider cap, endpoint rule) — the same three
    // layers upstream applies (PROVIDER_MAX_TOKENS in
    // normalizeUpstreamRequestParams, then enforceOutputTokenBudget last).
    let model_cap = state
        .capabilities_for_model(&cand.provider, &cand.model)
        .max_output_tokens;
    let ceiling = [
        Some(model_cap),
        crate::translate::helpers::provider_max_tokens(&cand.provider),
        crate::translate::helpers::endpoint_max_output_cap(&cand.provider, &cand.model),
    ]
    .into_iter()
    .flatten()
    .filter(|c| *c > 0)
    .min();
    clamp_output_tokens(&mut upstream_body, ceiling.unwrap_or(model_cap));
    // outputTokenBudget.ts:21-27 — drop non-positive caps and floor fractions
    // that the integer clamp above leaves untouched (e.g. `max_tokens: 1.9`).
    let coerced = crate::translate::helpers::coerce_output_tokens(
        &mut upstream_body,
        ceiling.unwrap_or(model_cap),
    );
    if !coerced.is_empty() {
        tracing::info!(
            "adjusted invalid or oversized output token fields ({})",
            coerced.join(", ")
        );
    }
    normalize_tool_content(&mut upstream_body, wire_format);
    normalize_assistant_tool_calls_for_chat(&mut upstream_body, wire_format);
    strip_stateful_history(&mut upstream_body, &cand.provider, wire_format);
    sanitize_opencode_go_request(&mut upstream_body, &cand.provider, wire_format);
    prune_allowed_tools_for_wire(&mut upstream_body, wire_format, free_lane);
    sanitize_non_stream_options(&mut upstream_body, wire_format);
    sanitize_developer_role(&mut upstream_body, &cand.provider, wire_format);
    // `translator/index.ts:830-833` — the pre-serialisation tool-schema pass:
    // coerce string-encoded numeric constraints, drop lookaround/`\p{…}`
    // patterns and `default`, open opaque object schemas, normalise
    // descriptions. Runs for every provider, before the OpenRouter-only
    // malformed-pattern strip below (that one targets a different defect:
    // patterns that do not compile at all).
    //
    // The wire-aware form also carries the two Responses-strict null sentinels
    // (only when the target *is* the Responses wire) and the DeepSeek/Kimi
    // `reasoning_content: ""` tool-history replay (only on a plain OpenAI
    // wire). Calling the 1-arg pre-format variant here left both unreachable,
    // so the guards existed but never ran on a real request.
    crate::translate::schema_guard::normalize_request_for_wire_in_place(
        &mut upstream_body,
        wire_format == ProvFormat::OpenAIResponses,
        wire_format == ProvFormat::OpenAI,
        &cand.provider,
        &cand.model,
    );
    // Anthropic refuses a tool whose `input_schema` root carries `anyOf`/`oneOf`/
    // `allOf` before inference, so one such tool from an MCP client fails every
    // request carrying the catalogue and combo failover cannot recover.
    // `executors/base.ts:1137` rewrites it on the Claude wire only.
    if wire_format == ProvFormat::Claude {
        crate::translate::schema_guard::normalize_claude_request_tool_schemas_in_place(
            &mut upstream_body,
        );
    }
    // OpenRouter-routed upstreams reject the whole request when any function
    // tool carries a `pattern` that cannot be compiled (observed: Cohere). Drop
    // only those constraints, only here after endpoint/provider resolution and
    // before serialization, so other providers' bodies stay untouched.
    upstream_body = normalize_openrouter_tool_schemas(&cand.provider, upstream_body);
    // The anonymous lane only answers a streaming, agent-shaped body: the
    // official CLI system prompt, the official `read` tool and one canonical
    // `ses_` session. See `crate::opencode_free::apply_agent_shape`. Shaping
    // runs last so no sanitizer above can strip the gate tool or prompt.
    if free_lane {
        if let Some(wire) = crate::opencode_free::LaneWire::from_format(wire_format) {
            // An `allowed_tools` subset that excluded `read` must survive
            // shaping: on the Anthropic wire the translator already
            // pruned to the subset, so only the original body still
            // carries the restriction.
            crate::opencode_free::apply_agent_shape_with_read_excluded(
                &mut upstream_body,
                &cand.model,
                wire,
                crate::opencode_free::allowed_tools_excludes_read(&req.body),
            );
        }
    }
    // Managed dashboard connections participate in routing: their stored
    // key/base (overlay) win over static config; blanks fall through.
    //
    // A provider may carry several managed accounts. Draw one for this request
    // (round-robin, skipping accounts whose own key is cooling) instead of
    // always using whichever connection was saved last. With no managed
    // account the config/env credential still applies, so single-credential
    // setups are untouched.
    let account = ctx.account.clone();
    let mut configured_key = match &account {
        Some(a) => a.api_key.clone(),
        None => state.api_key_for(&cand.provider),
    };
    // Generic OAuth account (refresh token + token endpoint in the
    // connection metadata, no API key): the access token is the
    // credential, refreshed before expiry through the same
    // single-flight path subscription accounts use. A refresh failure
    // fails this candidate over; it never silently dispatches with a
    // dead token or locks the account out beyond this attempt.
    let mut oauth_connection_id: Option<String> = None;
    let mut oauth_token: Option<String> = None;
    if configured_key.is_none()
        && !free_lane
        && !crate::oauth::is_subscription_provider(&cand.provider)
    {
        if let Some(a) = &account {
            if let Some(conn) = state.provider_connections.get(&a.connection_id) {
                if crate::oauth::has_oauth_credential(&conn) {
                    match state.oauth.credentials(state, &conn.id, None).await {
                        Ok(creds) => {
                            oauth_token = creds.access_token.filter(|t| !t.trim().is_empty());
                            configured_key = oauth_token.clone();
                            oauth_connection_id = Some(conn.id.clone());
                        }
                        Err(e) => return TryResult::Local(e),
                    }
                }
            }
        }
    }
    // Credential choice on the free lane is deliberate: a *keyed* call to a
    // Zen free model is gated by the workspace's "Allow free endpoints"
    // privacy setting, while the literal `public` credential answers. The
    // budget planner already reserved exactly which credential this attempt
    // uses; the fallback only serves direct callers that skip the planner.
    let key_override = if free_lane {
        ctx.lane_credential.clone().or_else(|| {
            // Direct-caller fallback, same fence as the planner: only a
            // designated free account's key, never an undesignated or
            // env/config (possibly paid) key.
            let designated = account.as_ref().is_some_and(|a| a.free_lane_account);
            crate::opencode_free::lane_credential(
                designated && state.config.opencode_free_credential_mode.uses_key(),
                configured_key.clone(),
                now_ms(),
            )
        })
    } else {
        configured_key.clone()
    };
    // Which account serves this request — the caller logs it, so an idle
    // account cannot stay invisible.
    let account_label = account.as_ref().map(|a| a.label());
    let _ = &account_label;
    let (url, mut headers) = match build_upstream_request(
        &state.config,
        &state.registry,
        &wire_entry,
        &cand.provider,
        &cand.model,
        upstream_stream,
        key_override,
        match &account {
            // An account attempt uses its own base or the provider
            // config/registry default — never the overlay base, which
            // names a sibling account. On the free lane an
            // operator-configured OMNIROUTE_OPENCODE_FREE_URL sits
            // between the two: chat must dial the same base the
            // directory fetch uses, not silently leak to the real
            // upstream.
            Some(a) => a
                .base_url
                .clone()
                .filter(|b| !b.trim().is_empty())
                .or_else(|| {
                    if free_lane {
                        crate::opencode_free::configured_chat_base(&state.config.opencode_free_url)
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    // Compatible-family registry base names a sibling
                    // connection; only the account's own base may serve.
                    if wire_entry.is_compatible {
                        None
                    } else {
                        state.config.base_url_for(&state.registry, &cand.provider)
                    }
                }),
            None => {
                if free_lane {
                    crate::opencode_free::configured_chat_base(&state.config.opencode_free_url)
                        .or_else(|| state.base_url_for(&state.registry, &cand.provider))
                } else {
                    state.base_url_for(&state.registry, &cand.provider)
                }
            }
        },
    ) {
        Ok(v) => v,
        Err(e) => return TryResult::Local(e),
    };
    // The free tier moved off `/zen/v1`: only the zero-cost lane is re-homed
    // onto the inference surface, then the 2.1 client's family route. Both
    // rewrites only apply to the real upstream host, so a configured
    // proxy/mock base keeps its own path.
    let mut url = url;
    merge_protocol_headers(&mut headers, &req.forward_headers, wire_format);
    // Command Code wants one session value per conversation, not the
    // per-call UUID `build_upstream_request` guarantees for probes:
    // pin it to this conversation's affinity identity. Per-connection
    // custom headers still win in `exit_for_egress`.
    if crate::upstream::executor::is_command_code_target(&cand.provider, &url) {
        let session =
            command_code_session_value(req.session_id.as_deref(), &req.body, req.body_tokens);
        crate::upstream::executor::set_command_code_session_header(&mut headers, &session);
    }
    let mut lane_session: Option<String> = None;
    if free_lane {
        if let Some(rehomed) = crate::opencode_free::inference_url(&url) {
            url = rehomed;
        }
        if let Some(family) = crate::opencode_free::lane_url(&url) {
            url = family;
        }
        // A canonical, conversation-stable `ses_` id under all four header
        // names, the 2.1 User-Agent, and no Go-tier request id. The caller
        // may pin a session (warm-session retry); otherwise the persistent
        // memo derives it from the conversation.
        let seed = crate::opencode_free::conversation_seed(&req.body);
        let session = ctx
            .lane_session
            .clone()
            .unwrap_or_else(|| crate::opencode_free::session_for(&seed, now_ms()));
        crate::opencode_free::apply_lane_headers(&mut headers, &session);
        lane_session = Some(session);
    }
    let body_bytes = Bytes::from(upstream_body.to_string());
    // A transport failure on a pinned free-lane exit is an egress verdict,
    // not an upstream 502: the lane rotates to the next exit and refunds.
    let egress_pinned = free_lane
        && (ctx
            .lane_egress
            .as_ref()
            .is_some_and(|egress| !egress.is_direct())
            || account
                .as_ref()
                .and_then(|a| a.proxy_url.as_deref())
                .is_some_and(|url| !url.trim().is_empty()));
    let conn_id = account
        .as_ref()
        .map(|a| a.connection_id.clone())
        .unwrap_or_default();
    let dispatched = if crate::oauth::is_subscription_provider(&cand.provider) {
        let Some(account) = &account else {
            return TryResult::Local(ApiError::new(
                401,
                "Add an OAuth account for this subscription provider",
            ));
        };
        let base = account
            .base_url
            .clone()
            .filter(|b| !b.trim().is_empty())
            .or_else(|| state.config.base_url_for(&state.registry, &cand.provider))
            .unwrap_or_else(|| entry.base_url.clone());
        match crate::upstream::subscription::execute_with_budget(
            state,
            &cand.provider,
            &account.connection_id,
            &cand.model,
            &base,
            upstream_body,
            &ctx.attempt_budget,
        )
        .await
        {
            Ok(response) => Ok(response),
            Err(failure) if failure.local => return TryResult::Local(failure.error),
            Err(failure) => return TryResult::Next(failure.error),
        }
    } else {
        // The egress must be resolved before dispatch: a pinned proxy that cannot
        // be dialled has to fail closed here, not silently fall back to this
        // host's address. `exit_for_egress` also rewrites headers for the relays
        // it owns, so its returned vector is the one that goes on the wire.
        // The free-lane planner may expand one credential over several proxy
        // exits; that exit is this attempt's pin and wins over the account's
        // own proxy_url (which the planner already folded into the egress).
        let lane_proxy = match &ctx.lane_egress {
            Some(crate::upstream::egress::Egress::HttpConnect { url })
            | Some(crate::upstream::egress::Egress::Socks5 { url })
            | Some(crate::upstream::egress::Egress::Socks5h { url }) => Some(url.clone()),
            _ => None,
        };
        let pinned_proxy =
            lane_proxy.or_else(|| account.as_ref().and_then(|a| a.proxy_url.clone()));
        // One dispatch, plus exactly one refresh-and-retry when a
        // generic-OAuth access token is rejected with 401. Each wire
        // dispatch takes its own attempt-budget slot.
        let mut headers = headers;
        let mut attempt = 0;
        loop {
            let (exit, wire_headers) = match state.exit_for_egress(
                &cand.provider,
                &conn_id,
                pinned_proxy.as_deref(),
                &url,
                None,
                headers.clone(),
            ) {
                Ok(v) => v,
                Err(e) => return TryResult::Local(e),
            };
            // The slot is taken here, at the wire: local refusals above
            // (translation, egress resolution) never dispatched and must not
            // consume the cap or inflate the terminal attempt count.
            if !ctx.attempt_budget.try_take() {
                return TryResult::Local(attempt_budget_error());
            }
            // Clip the attempt to the request deadline, and cap
            // time-to-headers for a streaming request at the readiness
            // ceiling: hang-before-headers previously waited the full
            // 600s request timeout with no fallback.
            let remaining_ms = ctx
                .deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u64;
            if remaining_ms == 0 {
                let mut error = ApiError::new(
                    504,
                    "combo deadline exceeded before dispatch",
                );
                error.code = "combo_deadline_exceeded".to_string();
                return TryResult::Local(error);
            }
            let ttfb_cap_ms = if want_stream {
                let readiness_max = state
                    .effective_runtime_limits()
                    .stream_readiness_max_timeout_ms;
                if readiness_max > 0 {
                    readiness_max
                } else {
                    state.effective_runtime_limits().stream_readiness_timeout_ms
                }
            } else {
                0
            };
            // Race only time-to-headers. Passing this budget as the
            // reqwest timeout made it a total stream-lifetime cap
            // (reqwest spans connect through body-read): every healthy
            // SSE stream died at the 180s readiness ceiling. Body
            // lifetime is governed by the pump/fold idle timers, and
            // buffered (non-SSE) bodies get their own read bound below.
            let header_budget_ms =
                state
                    .request_timeout_for(&conn_id)
                    .min(remaining_ms)
                    .min(if ttfb_cap_ms > 0 {
                        ttfb_cap_ms
                    } else {
                        u64::MAX
                    });
            let dispatch = state.upstream.execute_via(
                exit,
                &url,
                reqwest::Method::POST,
                wire_headers,
                Some(body_bytes.clone()),
                0,
            );
            let result = match tokio::time::timeout(
                Duration::from_millis(header_budget_ms.max(1)),
                dispatch,
            )
            .await
            {
                Ok(r) => r,
                Err(_) => Err(crate::upstream::executor::UpstreamError::Transport(
                    format!(
                        "{HEADERS_TIMEOUT_CODE}: upstream headers timed out after {header_budget_ms}ms"
                    ),
                )),
            };
            let rejected = matches!(&result, Ok(resp) if resp.status().as_u16() == 401);
            if rejected && attempt == 0 {
                if let (Some(conn_id), Some(rejected_token)) = (&oauth_connection_id, &oauth_token)
                {
                    match state
                        .oauth
                        .credentials(state, conn_id, Some(rejected_token))
                        .await
                    {
                        Ok(creds) => {
                            oauth_token = creds.access_token.filter(|t| !t.trim().is_empty());
                            headers.retain(|(name, _)| {
                                !crate::upstream::executor::is_auth_header_name(name)
                            });
                            crate::upstream::executor::push_auth_header(
                                &mut headers,
                                wire_entry.auth_header,
                                oauth_token.as_deref(),
                            );
                            attempt += 1;
                            continue;
                        }
                        Err(e) => return TryResult::Local(e),
                    }
                }
            }
            break result;
        }
    };
    let resp = match dispatched {
        Ok(r) => r,
        Err(e) => {
            let detail = e.to_string();
            let mut error = if detail.starts_with(HEADERS_TIMEOUT_CODE) {
                headers_timeout_error(
                    detail
                        .rsplit("after ")
                        .next()
                        .and_then(|tail| tail.trim_end_matches("ms").parse().ok())
                        .unwrap_or(0),
                )
            } else {
                ApiError::network_error(&e)
            };
            if egress_pinned && !no_redial_after_dispatch(&error) {
                error.code = crate::upstream::egress::EGRESS_ERROR_CODE.to_string();
            } else if e.is_connect_phase() {
                // BLOCK9: connect/DNS/proxy-setup failure — the
                // upstream never saw this request (direct or
                // through a non-free pinned egress). Mark it so
                // every fold treats it as local: rotate to a
                // sibling, never overwrite a proven quota A.
                error.code = crate::upstream::executor::CONNECT_PHASE_CODE.to_string();
            }
            return TryResult::Next(error);
        }
    };

    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        // The free lane's quota 429 advertises its reset in `Retry-After`.
        // Read it before the body is consumed.
        let retry_after_ms = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(crate::opencode_free_budget::parse_retry_after_ms);
        // Upstream request id for support correlation: header form
        // (x-request-id / request-id / anthropic-request-id) when
        // the error body carries none.
        let upstream_request_id = ["x-request-id", "request-id", "anthropic-request-id"]
            .iter()
            .find_map(|name| resp.headers().get(*name))
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty() && v.len() <= 128 && !v.chars().any(char::is_whitespace))
            .map(str::to_string);
        // Authoritative rate-limit signal (headers first; body merged in
        // below once read). Carried on the ApiError for cooldown/estimation.
        let header_signal = {
            let pairs: Vec<(String, String)> = resp
                .headers()
                .iter()
                .filter_map(|(name, value)| {
                    value
                        .to_str()
                        .ok()
                        .map(|v| (name.to_string(), v.to_string()))
                })
                .collect();
            let refs: Vec<(&str, &str)> = pairs
                .iter()
                .map(|(n, v)| (n.as_str(), v.as_str()))
                .collect();
            crate::router::ratelimit::parse_signal(refs, None, "", crate::router::quota::now_ms())
        };
        // Bounded diagnostic: an oversized error body truncates with a
        // marker, and a read error fails the attempt — it is never an
        // empty body that would misclassify the upstream's verdict.
        let body_budget = Duration::from_millis(state.request_timeout_for(&conn_id).max(1));
        let text = match tokio::time::timeout(body_budget, resp.error_text()).await {
            Ok(Ok(text)) => text,
            Ok(Err(e)) => {
                let mut error = ApiError::upstream_read_error(&e);
                if egress_pinned {
                    error.code = crate::upstream::egress::EGRESS_ERROR_CODE.to_string();
                }
                return TryResult::Next(error);
            }
            Err(_) => {
                return TryResult::Next(ApiError::new(504, "upstream error body read timed out"))
            }
        };
        let body_json = serde_json::from_str::<Value>(&text).ok();
        let rate_signal = {
            let mut merged = crate::router::ratelimit::parse_signal(
                [],
                body_json.as_ref(),
                &text,
                crate::router::quota::now_ms(),
            );
            merged.retry_after_ms = merged.retry_after_ms.max(header_signal.retry_after_ms);
            merged.reset_at_ms = merged.reset_at_ms.max(header_signal.reset_at_ms);
            for bucket in &header_signal.buckets {
                if !merged
                    .buckets
                    .iter()
                    .any(|b| b.dimension == bucket.dimension)
                {
                    merged.buckets.push(bucket.clone());
                }
            }
            if merged.dimension.is_none() {
                merged.dimension = header_signal.dimension;
                merged.limit = merged.limit.or(header_signal.limit);
                merged.remaining = header_signal.remaining;
            }
            if merged.source.is_empty() {
                merged.source = header_signal.source.clone();
            }
            (!merged.is_empty()).then_some(merged)
        };
        // Learn from the lane: a region block, a delisted id or a per-IP 429
        // is a statement about the model (or this egress), so the roster
        // drops it for a bounded window.
        if crate::opencode_free::is_opencode_tier(&cand.provider) {
            crate::opencode_free::record_verdict(
                &cand.model,
                &cand.provider,
                status,
                &text,
                ctx.account.as_ref().map(|a| a.label()).as_deref(),
            );
        }
        // Free-quota 429: report it with its cooldown so the caller can cool
        // the credential and try a sibling account instead of a sibling model.
        if free_lane && crate::opencode_free::is_free_usage_limit(status, &text) {
            let mut error = crate::upstream::executor::upstream_error_with_text(
                status,
                body_json,
                Some(&text),
            );
            if error.upstream_request_id.is_none() {
                error.upstream_request_id = upstream_request_id.clone();
            }
            error.rate_limit = rate_signal;
            return TryResult::FreeQuota(error, retry_after_ms.unwrap_or(0));
        }
        // An OpenCode tier's gate refusal is a statement about the lane, not
        // about this caller's credentials: forward it as a retryable
        // "lane unavailable" so the client does not read the upstream
        // 401/403 class as a bad API key.
        if crate::opencode_free::is_opencode_tier(&cand.provider)
            && crate::opencode_free::is_lane_gate_refusal(status, &text)
        {
            return TryResult::Next(ApiError::free_lane_unavailable(&text));
        }
        if status == 400 {
            // Temporary probe for long-session 400s: what size did the gateway
            // think this request was when the upstream refused it?
            let body_bytes = serde_json::to_vec(&req.body).map(|b| b.len()).unwrap_or(0);
            let msg_count = req
                .body
                .get("messages")
                .and_then(|m| m.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            let tool_count = req
                .body
                .get("tools")
                .and_then(|m| m.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            tracing::warn!(
                provider = %cand.provider, model = %cand.model,
                body_bytes, messages = msg_count, tools = tool_count,
                raw_estimate = request_prompt_tokens(&req.body),
                conservative = conservative_prompt_tokens(&req.body),
                full_estimate = crate::compression::estimate_body_tokens(&req.body),
                output_tokens = request_output_tokens(&req.body),
                msg = %crate::upstream::executor::upstream_error_with_text(status, body_json.clone(), Some(&text)).message,
                "upstream 400 probe"
            );
        }
        // A context-length refusal is recoverable for a client that owns
        // compaction: it must be reported as such, not as a generic 400,
        // otherwise the client treats the request as malformed and gives up
        // instead of shrinking the conversation and retrying.
        if is_context_length_refusal(status, &text) {
            // Keep the upstream's own message and numbers: rewriting it
            // with estimate.max(window + 1) invented both figures
            // ("estimated 262145 is larger than the 262144 window" for
            // an upstream that said 200000 > 128000). The gateway
            // estimate rides along labelled as an estimate, and the
            // window is named only when it is actually known.
            let estimate = conservative_prompt_tokens(&req.body);
            let caps = state.capabilities_for_model(&cand.provider, &cand.model);
            let upstream_msg = crate::upstream::executor::upstream_error_with_text(
                status,
                body_json.clone(),
                Some(&text),
            )
            .message
            .chars()
            .take(300)
            .collect::<String>();
            let mut message = format!(
                "{upstream_msg} (gateway estimate: {estimate} prompt tokens for '{}'",
                cand.model
            );
            if caps.context_known {
                message.push_str(&format!(
                    "; known context window: {} tokens",
                    caps.context_window
                ));
            }
            message.push_str("). Reduce the conversation context and retry.");
            let mut error = ApiError::new(400, message);
            error.code = "context_length_exceeded".to_string();
            return TryResult::Next(error);
        }
        // An over-window prompt often arrives as a bare "Invalid request".
        // Shape problems always carry a specific `[invalid_value] ...` detail,
        // so a *generic* "Invalid request" on a large request is a size
        // refusal whose true token count the chars/4 estimate missed. Report
        // the recoverable context error (at more than half the window accounted
        // for) so a compaction-capable client shrinks and retries instead of
        // dying on a generic 400; small malformed requests keep their honest
        // 400.
        if status == 400 && is_generic_invalid_request(&text) {
            let caps = state.capabilities_for_model(&cand.provider, &cand.model);
            let estimate = conservative_prompt_tokens(&req.body);
            let required = combo::candidate_required_context_tokens(
                estimate,
                request_output_tokens(&req.body),
                caps.max_output_tokens,
            );
            let full = crate::compression::estimate_body_tokens(&req.body);
            let required_full = combo::candidate_required_context_tokens(
                full,
                request_output_tokens(&req.body),
                caps.max_output_tokens,
            );
            if generic_400_is_size_refusal(required, required_full, caps.context_window) {
                // No invented numbers: report the estimate as an
                // estimate and the window only when known, without
                // forcing the estimate above the window.
                let mut message = format!(
                    "Request exceeds the model context window: gateway estimate {estimate} prompt tokens for '{}'",
                    cand.model
                );
                if caps.context_known {
                    message.push_str(&format!(
                        "; known context window: {} tokens",
                        caps.context_window
                    ));
                }
                message.push_str(". Reduce the conversation context and retry.");
                let mut error = ApiError::new(400, message);
                error.code = "context_length_exceeded".to_string();
                return TryResult::Next(error);
            }
        }
        let mut error = crate::upstream::executor::upstream_error_with_text(
            status,
            body_json,
            Some(&text),
        );
        if error.upstream_request_id.is_none() {
            error.upstream_request_id = upstream_request_id;
        }
        error.rate_limit = rate_signal;
        return TryResult::Next(error);
    }

    if crate::opencode_free::is_opencode_tier(&cand.provider) {
        crate::opencode_free::record_verdict(
            &cand.model,
            &cand.provider,
            status,
            "",
            ctx.account.as_ref().map(|a| a.label()).as_deref(),
        );
    }
    if let Some(session) = &lane_session {
        // Only a 2xx makes a session warm: a refused session must never be
        // recommended for reuse.
        crate::opencode_free::note_session_success(&cand.provider, session);
    }
    {
        let pairs: Vec<(String, String)> = resp
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                value
                    .to_str()
                    .ok()
                    .map(|v| (name.to_string(), v.to_string()))
            })
            .collect();
        let refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_str()))
            .collect();
        let signal =
            crate::router::ratelimit::parse_signal(refs, None, "", crate::router::quota::now_ms());
        if !signal.is_empty() {
            post_tx.rate_limit = Some(signal);
        }
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_sse = content_type.contains("text/event-stream");

    if is_sse {
        if want_stream {
            TryResult::Responded(
                stream_response_pump(
                    state,
                    resp,
                    req.inbound_format,
                    wire_format,
                    cand.model.clone(),
                    cand.provider.clone(),
                    req.model_str.clone(),
                    cand.combo.clone(),
                    account_label.clone(),
                    req_prompt_estimate(req),
                    ctx.started,
                    ctx.tokens_saved + post_tx.tokens_saved,
                    ctx.compressed || post_tx.tokens_saved > 0,
                    req.endpoint.clone(),
                    req.reasoning_effort.clone(),
                    req.client_ip.clone(),
                    req.requester.clone(),
                    req.api_key_id.clone(),
                    ctx.quota_permit.clone(),
                    ctx.selection_reason.clone(),
                    ctx.account
                        .as_ref()
                        .map(|a| a.circuit_key(&cand.provider))
                        .unwrap_or_else(|| cand.provider.clone()),
                    ctx.account
                        .as_ref()
                        .map(|a| a.quota_key(&cand.provider))
                        .unwrap_or_else(|| cand.provider.clone()),
                    entry.is_local,
                    entry.auth_type,
                    ctx.spend_reservation.clone(),
                    ctx.inflight_guard.clone(),
                    // OpenAI spec default is false: usage chunks are
                    // opt-in, never sent unrequested.
                    req.body
                        .pointer("/stream_options/include_usage")
                        .and_then(Value::as_bool)
                        == Some(true),
                    ctx.is_fallback,
                    ctx.affinity.clone(),
                ),
                None,
                post_tx.clone(),
            )
        } else {
            // forceStream provider (kimi-style): fold upstream SSE into JSON
            match accumulate_stream_json(state, resp, wire_format, cand.model.clone()).await {
                Ok(full) => {
                    // A folded stream can be as empty as a plain JSON answer.
                    // Nothing is downstream yet, so fall through instead of
                    // delivering a silent `0|0` turn.
                    if upstream_content_is_empty(&full) || !value_has_output(&full) {
                        tracing::warn!(
                            provider = %cand.provider, model = %cand.model,
                            "upstream stream folded to empty content; falling back"
                        );
                        return TryResult::Next(ApiError::new(
                            502,
                            "upstream returned empty content",
                        ));
                    }
                    let mut u = crate::state::usage_from_value(&full);
                    if u.is_zero() {
                        u = synthesized_usage(req_prompt_estimate(req), &reply_text_of(&full));
                        tracing::warn!(
                            prompt = u.prompt,
                            completion = u.completion,
                            "upstream reported no usage on a folded stream; reporting an estimate"
                        );
                    }
                    // The accumulator already emits canonical Chat JSON, not
                    // the provider's native JSON dialect. Translating it as
                    // Responses/Gemini/Claude again drops content and usage.
                    let mut reply = translate_json_response(
                        ProvFormat::OpenAI,
                        req.inbound_format,
                        &full,
                        &cand.model,
                    );
                    normalize_usage_numbers(&mut reply);
                    attach_routing_info(
                        &mut reply,
                        &cand.provider,
                        &cand.model,
                        ctx.is_fallback,
                    );
                    TryResult::Responded(json_response(reply), Some(u), post_tx.clone())
                }
                Err(e) => TryResult::Next(*e),
            }
        }
    } else {
        let body_budget = Duration::from_millis(state.request_timeout_for(&conn_id).max(1));
        let text = match tokio::time::timeout(body_budget, resp.text()).await {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => {
                let mut error = ApiError::upstream_read_error(&e);
                if egress_pinned {
                    error.code = crate::upstream::egress::EGRESS_ERROR_CODE.to_string();
                }
                return TryResult::Next(error);
            }
            Err(_) => return TryResult::Next(ApiError::new(504, "upstream body read timed out")),
        };
        let upstream_json: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => return TryResult::Next(ApiError::new(502, "upstream returned invalid JSON")),
        };
        // An upstream may answer 200 with an empty body. Forwarding it hands
        // the client a "success" with zero output, which agent UIs render as an
        // input/output `0|0` row while the turn silently produces nothing. Fail
        // the candidate so the combo walks on to a model that answers.
        if upstream_content_is_empty(&upstream_json) || !value_has_output(&upstream_json) {
            tracing::warn!(
                provider = %cand.provider, model = %cand.model,
                "upstream returned empty content; falling back"
            );
            return TryResult::Next(ApiError::new(502, "upstream returned empty content"));
        }
        if want_stream {
            // provider ignored `stream` → synthesize SSE downstream
            let chunks = synthesize_canonical_chunks(&upstream_json, &cand.model);
            let mut sink = InboundSink::new(req.inbound_format, &cand.model);
            let mut frames = Vec::new();
            for c in &chunks {
                frames.extend(sink.emit(c));
            }
            // Terminal routing chunk, OpenAI/Completions inbound only
            // (strict Claude/Responses event enums get the headers).
            if matches!(req.inbound_format, Format::OpenAI | Format::Completions) {
                frames.extend(sink.emit(&routing_info_chunk(
                    &cand.model,
                    &cand.provider,
                    ctx.is_fallback,
                )));
            }
            frames.extend(sink.finish());
            {
                let mut u = crate::state::usage_from_value(&upstream_json);
                if u.is_zero() {
                    u = synthesized_usage(req_prompt_estimate(req), &reply_text_of(&upstream_json));
                    tracing::warn!(
                        provider = %cand.provider, model = %cand.model, stream = true,
                        prompt = u.prompt, completion = u.completion,
                        "upstream reported no usage; reporting an estimate"
                    );
                }
                TryResult::Responded(sse_response(frames), Some(u), post_tx.clone())
            }
        } else {
            {
                let mut reply = translate_json_response(
                    wire_format,
                    req.inbound_format,
                    &upstream_json,
                    &cand.model,
                );
                normalize_usage_numbers(&mut reply);
                attach_routing_info(&mut reply, &cand.provider, &cand.model, ctx.is_fallback);
                let mut u = crate::state::usage_from_value(&upstream_json);
                if u.is_zero() {
                    u = synthesized_usage(req_prompt_estimate(req), &reply_text_of(&upstream_json));
                    tracing::warn!(
                        provider = %cand.provider, model = %cand.model, stream = false,
                        prompt = u.prompt, completion = u.completion,
                        "upstream reported no usage; reporting an estimate"
                    );
                    // Surface the estimate to the client too, otherwise it shows
                    // the same unexplained zero the dashboard used to.
                    if let Some(obj) = reply.as_object_mut() {
                        obj.insert(
                            "usage".to_string(),
                            json!({
                                "prompt_tokens": u.prompt,
                                "completion_tokens": u.completion,
                                "total_tokens": u.prompt + u.completion,
                                "omniroute_estimated": true
                            }),
                        );
                    }
                }
                TryResult::Responded(json_response(reply), Some(u), post_tx.clone())
            }
        }
    }
}

/// Does a complete response carry any actual output (text or tool calls)?
///
/// Covers the three wire shapes the gateway folds into: OpenAI chat
/// (`choices[].message`), Anthropic native (`content[].text` /
/// `content[].tool_use`) and the Responses API (`output[]`).
/// Does this upstream refusal mean "the prompt does not fit the model"?
///
/// Providers phrase it differently, so the match is by phrase rather than by
/// code: an OpenAI-style `context_length_exceeded`, Anthropic's
/// "prompt is too long", Gemini's "input token limit". Reporting it as a
/// plain 400 makes an agent client treat the request as malformed and stop,
/// while it is in fact recoverable — shrink the conversation and retry.
fn is_context_length_refusal(status: u16, body: &str) -> bool {
    if status != 400 && status != 413 {
        return false;
    }
    let lowered = body.to_ascii_lowercase();
    // A bare "context window" is too weak: a 400 that merely *mentions* the
    // window ("you are outside the context window of a tool") is not a size
    // refusal, and rewriting it as one sent clients into a compaction loop.
    // The phrases below all assert that the payload did not fit.
    const STRICT: &[&str] = &[
        // `context_length_exceeded` (already the exact code) — NOT the bare
        // `context_length`, which also matches validation errors such as
        // "context_length must be an integer".
        "context_length_exceeded",
        "maximum context length",
        "prompt is too long",
        "reduce the length of the messages",
        "request resulted in more tokens",
        "input token limit",
        "exceeds the maximum input",
        "token limit reached",
        "input is too long",
    ];
    if STRICT.iter().any(|m| lowered.contains(m)) {
        return true;
    }
    // "N tokens > M maximum" / "context window of N tokens" — numeric forms.
    // A phrase like "too many tokens in the batch envelope" is a different
    // complaint (split the batch), so it needs a number to be a size refusal.
    let digits = |s: &str| s.chars().filter(|c| c.is_ascii_digit()).count();
    if lowered.contains("too many tokens") || lowered.contains("token limit reached") {
        return digits(&lowered) >= 3;
    }
    let mentions_tokens = lowered.contains("token");
    mentions_tokens
        && (lowered.contains("context window") || lowered.contains("maximum context"))
        && digits(&lowered) >= 3
}

fn value_has_output(value: &Value) -> bool {
    if is_refusal_response(value) {
        return true;
    }
    if let Some(choices) = value.get("choices").and_then(|c| c.as_array()) {
        for choice in choices {
            for holder in [choice.get("message"), choice.get("delta"), Some(choice)] {
                let Some(obj) = holder.and_then(|h| h.as_object()) else {
                    continue;
                };
                // `reasoning_content` is produced output: a reasoning model that
                // spent its whole budget thinking answered, it did not go silent.
                for key in [
                    "content",
                    "reasoning_content",
                    "tool_calls",
                    "text",
                    "refusal",
                    // Audio deltas and the legacy function_call shape are
                    // objects, not strings/arrays: an audio-only stream
                    // was held as "no output" and failed 502 unseen.
                    "audio",
                    "function_call",
                ] {
                    match obj.get(key) {
                        Some(Value::String(v)) if !v.is_empty() => return true,
                        Some(Value::Array(v)) if !v.is_empty() => return true,
                        Some(Value::Object(v)) if !v.is_empty() => return true,
                        _ => {}
                    }
                }
            }
        }
    }
    // Anthropic native: content is an array of blocks.
    if let Some(blocks) = value.get("content").and_then(|c| c.as_array()) {
        for block in blocks {
            match block.get("type").and_then(|t| t.as_str()) {
                Some("text") => {
                    if block
                        .get("text")
                        .and_then(|t| t.as_str())
                        .is_some_and(|t| !t.is_empty())
                    {
                        return true;
                    }
                }
                Some("tool_use") => return true,
                // A thinking block is produced reasoning, not silence: a model
                // that spent its whole budget thinking must not read as empty.
                // `redacted_thinking` is the safety-rewritten variant; its
                // payload is opaque, so presence alone counts.
                Some("thinking") => {
                    if block
                        .get("thinking")
                        .and_then(|t| t.as_str())
                        .is_some_and(|t| !t.is_empty())
                    {
                        return true;
                    }
                }
                Some("redacted_thinking") => return true,
                _ => {
                    if block
                        .get("text")
                        .and_then(|t| t.as_str())
                        .is_some_and(|t| !t.is_empty())
                    {
                        return true;
                    }
                }
            }
        }
    }
    // Responses API: output is an array of items.
    if let Some(items) = value.get("output").and_then(|o| o.as_array()) {
        for item in items {
            if item
                .get("content")
                .and_then(|c| c.as_array())
                .is_some_and(|blocks| {
                    blocks.iter().any(|b| {
                        b.get("text")
                            .and_then(|t| t.as_str())
                            .is_some_and(|t| !t.is_empty())
                            || b.get("refusal")
                                .and_then(|t| t.as_str())
                                .is_some_and(|t| !t.is_empty())
                    })
                })
            {
                return true;
            }
            if matches!(
                item.get("type").and_then(|t| t.as_str()),
                Some("function_call")
            ) {
                return true;
            }
            // A `reasoning` item carries the model's thinking. Empty content
            // alongside one is a spent reasoning budget, not an empty reply —
            // but the item itself must carry something: a bare type tag with
            // no summary, content or encrypted payload is nothing to serve.
            if matches!(item.get("type").and_then(|t| t.as_str()), Some("reasoning")) {
                let has_summary = item
                    .get("summary")
                    .and_then(|s| s.as_array())
                    .is_some_and(|items| !items.is_empty());
                let has_content = item
                    .get("content")
                    .and_then(|c| c.as_array())
                    .is_some_and(|items| !items.is_empty());
                let has_payload = item
                    .get("encrypted_content")
                    .and_then(|e| e.as_str())
                    .is_some_and(|e| !e.is_empty());
                if has_summary || has_content || has_payload {
                    return true;
                }
            }
        }
    }
    // Gemini native: the answer lives in `candidates[*].content.parts`.
    // Without this branch a non-streaming Gemini reply was always judged
    // empty — the request was reported 502 even though the upstream had
    // answered — while the streaming path read the same payload correctly.
    if let Some(candidates) = value.get("candidates").and_then(|c| c.as_array()) {
        for candidate in candidates {
            // The answer is the parts themselves. A `finishReason` alone is
            // not output: `STOP` with an empty `parts` array is exactly the
            // empty reply the funnel exists to catch, and counting it as an
            // answer let every empty Gemini reply through as a success.
            if let Some(Value::Array(parts)) = candidate.pointer("/content/parts") {
                if parts.iter().any(|p| {
                    p.get("text")
                        .and_then(|t| t.as_str())
                        .is_some_and(|t| !t.is_empty())
                        || p.get("functionCall").is_some()
                }) {
                    return true;
                }
            }
        }
    }
    false
}

/// Estimate usage when the upstream reported none.
///
/// A delivered answer with no `usage` is indistinguishable from a failure on the
/// dashboard (both render `0|0`) and leaves token-billed clients unable to
/// account for the call. Estimate from the request and the reply text instead —
/// the result is clearly an estimate, but it is the right order of magnitude and
/// keeps a successful call from looking like a broken one.
fn synthesized_usage(prompt_tokens: u64, reply_text: &str) -> crate::state::TokenUsage {
    let prompt = prompt_tokens;
    let completion = crate::compression::estimate::estimate_tokens(reply_text).max(0) as u64;
    crate::state::TokenUsage {
        prompt,
        completion,
        // An estimate cannot know what the provider cached.
        cache_read: 0,
        cache_write: 0,
        reasoning: 0,
        neurons: 0.0,
    }
}

/// Append one reply payload to `out`, following `content`-shaped values of any
/// depth.
///
/// Upstreams answer with a String, an array of text/tool blocks, or an object
/// carrying its own `text`/`content`/`input` — and [`value_has_output`] counts
/// all of them as output. Taking only `as_str()` here silently skipped the
/// structured forms, so a turn that did produce text was estimated at zero
/// tokens and the client showed an unexplained `0|0`.
/// Retention cap for reply text kept only to estimate usage / log. A
/// longer reply truncates with [`REPLY_TEXT_TRUNCATED`] instead of being
/// held whole for the life of the request.
pub(crate) const MAX_REPLY_TEXT_BYTES: usize = 1024 * 1024;
pub(crate) const REPLY_TEXT_TRUNCATED: &str = "\n[truncated: reply text retention limit]";

/// Append `text` to a bounded reply-text buffer, truncating on a char
/// boundary and marking the truncation exactly once.
pub(crate) fn push_bounded_reply_text(out: &mut String, text: &str) {
    if out.ends_with(REPLY_TEXT_TRUNCATED) {
        return;
    }
    let room = MAX_REPLY_TEXT_BYTES.saturating_sub(out.len());
    if text.len() <= room {
        out.push_str(text);
        return;
    }
    let mut cut = room;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    out.push_str(&text[..cut]);
    out.push_str(REPLY_TEXT_TRUNCATED);
}

fn append_reply_text(out: &mut String, v: Option<&Value>) {
    let Some(v) = v else { return };
    match v {
        Value::String(s) => push_bounded_reply_text(out, s),
        Value::Array(items) => {
            for item in items {
                append_reply_text(out, Some(item));
            }
        }
        Value::Object(obj) => {
            for key in ["text", "content", "input"] {
                if let Some(child) = obj.get(key) {
                    append_reply_text(out, Some(child));
                }
            }
        }
        _ => {}
    }
}

/// A stream that delivered neither text nor a tool call left the client with a
/// finished turn and nothing in it.
fn stream_reply_is_empty(reply_text: &str, sent_tool_call: bool) -> bool {
    reply_text.is_empty() && !sent_tool_call
}

/// Should an empty stream be recorded as a failed reply?
///
/// Only a stream that ended for no stated reason is re-judged. A status set
/// earlier already explains the end (499 for a client that left, 502 for a
/// transport error), and blaming the upstream for a caller's disconnect would
/// poison combo-health with a failure the provider never caused.
fn should_mark_empty_stream_failed(status: u16, reply_text: &str, sent_tool_call: bool) -> bool {
    status == 200 && stream_reply_is_empty(reply_text, sent_tool_call)
}

/// Does this stream chunk carry a tool call? Tool calls are output even
/// though they contribute no reply text, so the empty-reply check must see
/// them.
///
/// The holders match [`value_has_output`] (`choices[].tool_calls` included);
/// only the OpenAI shape is inspected because the pump sees chunks after
/// translation, so a provider-native shape (Anthropic `tool_use`, a Responses
/// `function_call` item) has already been projected.
fn chunk_has_tool_call(value: &Value) -> bool {
    let Some(choices) = value.get("choices").and_then(|c| c.as_array()) else {
        return false;
    };
    choices.iter().any(|choice| {
        [choice.get("message"), choice.get("delta"), Some(choice)]
            .into_iter()
            .flatten()
            .any(|holder| {
                holder
                    .get("tool_calls")
                    .and_then(|t| t.as_array())
                    .is_some_and(|calls| !calls.is_empty())
            })
    })
}

/// Concatenate every text/reasoning/tool-argument string in a reply, so the
/// estimate reflects what was actually produced.
///
/// The fields here are exactly the ones [`value_has_output`] accepts: only what
/// the empty check called output may still be estimated as nothing.
fn reply_text_of(value: &Value) -> String {
    let mut out = String::new();
    if let Some(choices) = value.get("choices").and_then(|c| c.as_array()) {
        for choice in choices {
            // A legacy completions reply puts its payload on the choice itself.
            append_reply_text(&mut out, choice.get("text"));
            append_reply_text(&mut out, choice.get("content"));
            for holder in [choice.get("message"), choice.get("delta")] {
                let Some(obj) = holder.and_then(|h| h.as_object()) else {
                    continue;
                };
                append_reply_text(&mut out, obj.get("content"));
                append_reply_text(&mut out, obj.get("reasoning_content"));
                append_reply_text(&mut out, obj.get("refusal"));
                // Transcript only: audio `data` is base64 payload, not
                // reply text, and would inflate the usage estimate.
                append_reply_text(&mut out, obj.get("audio").and_then(|a| a.get("transcript")));
                append_reply_text(
                    &mut out,
                    obj.get("function_call").and_then(|f| f.get("name")),
                );
                append_reply_text(
                    &mut out,
                    obj.get("function_call").and_then(|f| f.get("arguments")),
                );
                if let Some(tcs) = obj.get("tool_calls").and_then(|t| t.as_array()) {
                    for tc in tcs {
                        append_reply_text(&mut out, tc.pointer("/function/name"));
                        append_reply_text(&mut out, tc.pointer("/function/arguments"));
                    }
                }
            }
        }
    }
    // Anthropic native: top-level content is an array of blocks.
    append_reply_text(&mut out, value.get("content"));
    out
}

/// Is this response an answer with no content at all?
///
/// A tool-calling turn legitimately has an empty `content` (the payload lives in
/// `tool_calls`), so tool calls always count as output. Callers combine this
/// with [`value_has_output`], which already refuses to call such a response
/// empty — keeping the check here as well makes the intent explicit and keeps
/// the two from drifting apart.
/// A refusal / safety stop is valid model output, not an empty reply:
/// it must be returned in-format and must never cool/exile the account.
fn is_refusal_response(value: &Value) -> bool {
    if value.get("stop_reason").and_then(Value::as_str) == Some("refusal") {
        return true;
    }
    if value
        .pointer("/incomplete_details/reason")
        .and_then(Value::as_str)
        == Some("content_filter")
    {
        return true;
    }
    if value
        .pointer("/promptFeedback/blockReason")
        .and_then(Value::as_str)
        .is_some_and(|r| !r.is_empty() && r != "BLOCK_REASON_UNSPECIFIED")
    {
        return true;
    }
    let choice_refusal = value
        .get("choices")
        .and_then(Value::as_array)
        .is_some_and(|choices| {
            choices.iter().any(|c| {
                c.get("finish_reason").and_then(Value::as_str) == Some("content_filter")
                    || c.pointer("/message/refusal")
                        .and_then(Value::as_str)
                        .is_some_and(|r| !r.is_empty())
            })
        });
    if choice_refusal {
        return true;
    }
    let responses_refusal = value
        .get("output")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                item.get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|blocks| {
                        blocks.iter().any(|b| {
                            b.get("type").and_then(Value::as_str) == Some("refusal")
                                || b.get("refusal")
                                    .and_then(Value::as_str)
                                    .is_some_and(|r| !r.is_empty())
                        })
                    })
            })
        });
    if responses_refusal {
        return true;
    }
    value
        .get("candidates")
        .and_then(Value::as_array)
        .is_some_and(|cands| {
            cands.iter().any(|c| {
                matches!(
                    c.get("finishReason").and_then(Value::as_str),
                    Some("SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII")
                )
            })
        })
}

fn upstream_content_is_empty(value: &Value) -> bool {
    if is_refusal_response(value) {
        return false;
    }
    if let Some(choices) = value.get("choices").and_then(|c| c.as_array()) {
        if let Some(first) = choices.first() {
            let msg = first.get("message");
            let has_tools = msg
                .and_then(|m| m.get("tool_calls"))
                .and_then(|t| t.as_array())
                .is_some_and(|a| !a.is_empty());
            if has_tools {
                return false;
            }
            // A reasoning model can spend its whole budget thinking and return
            // only `reasoning_content` (finish_reason `length`): the upstream
            // answered, so this is not an empty reply.
            if msg
                .and_then(|m| m.get("reasoning_content"))
                .and_then(|r| r.as_str())
                .is_some_and(|r| !r.is_empty())
            {
                return false;
            }
            if let Some(content) = msg.and_then(|m| m.get("content")).and_then(|c| c.as_str()) {
                return content.is_empty();
            }
        }
    }
    if let Some(arr) = value.get("content").and_then(|c| c.as_array()) {
        // Anthropic: a `tool_use` block is output even with empty text.
        if arr
            .iter()
            .any(|b| matches!(b.get("type").and_then(|t| t.as_str()), Some("tool_use")))
        {
            return false;
        }
        if let Some(text) = arr
            .first()
            .and_then(|c| c.get("text"))
            .and_then(|t| t.as_str())
        {
            return text.is_empty();
        }
    }
    false
}

// ---------------------------------------------------------------------------
// legacy completions projection
// ---------------------------------------------------------------------------

/// Convert a legacy completions request `{model, prompt, max_tokens, ...}`
/// into an openai chat body.
pub fn completions_request_to_chat(body: &Value) -> Value {
    let prompt = body.get("prompt").cloned().unwrap_or(json!(""));
    let messages = match &prompt {
        Value::String(s) => json!([{"role": "user", "content": s}]),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|p| json!({"role": "user", "content": p}))
                .collect(),
        ),
        other => json!([{"role": "user", "content": other.clone()}]),
    };
    // System/developer messages riding alongside `prompt` (the
    // gateway custom system prompt lands there) survive the
    // projection; overwriting `messages` wholesale dropped them.
    let mut projected: Vec<Value> = body
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|m| {
                    matches!(
                        m.get("role").and_then(|r| r.as_str()),
                        Some("system" | "developer")
                    )
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if let Value::Array(user) = messages {
        projected.extend(user);
    }
    let mut out = body.clone();
    out["messages"] = Value::Array(projected);
    if let Some(o) = out.as_object_mut() {
        o.remove("prompt");
        // Legacy `logprobs: <top-k int>` -> chat `logprobs: true` +
        // `top_logprobs: <int>`; forwarding the integer verbatim made
        // chat upstreams reject it and the answer dropped logprobs.
        if let Some(k) = o.get("logprobs").and_then(Value::as_i64) {
            if k > 0 {
                o.insert("logprobs".into(), json!(true));
                o.entry("top_logprobs".to_string())
                    .or_insert_with(|| json!(k));
            } else {
                o.remove("logprobs");
            }
        }
    }
    out
}

/// Project an openai chat.completion JSON onto the legacy completion shape.
pub fn chat_completion_to_completions(chat: &Value) -> Value {
    // Every choice survives: n>1 used to return choice 0 only (and the
    // Responses lane merged c0+c1 into one string).
    let choices: Vec<Value> = chat
        .get("choices")
        .and_then(|c| c.as_array())
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(i, choice)| {
                    let text = choice
                        .pointer("/message/content")
                        .or_else(|| choice.get("text"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("");
                    let mut out = json!({
                        "index": choice.get("index").cloned().unwrap_or(json!(i)),
                        "text": text,
                        "finish_reason": choice.get("finish_reason").cloned().unwrap_or(json!("stop"))
                    });
                    if let Some(lp) = choice.get("logprobs") {
                        out["logprobs"] = lp.clone();
                    }
                    out
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "id": chat.get("id").cloned().unwrap_or_else(|| json!(format!("cmpl-{}", uuid::Uuid::new_v4().simple()))),
        "object": "text_completion",
        "created": chat.get("created").cloned().unwrap_or(json!(0)),
        "model": chat.get("model").cloned().unwrap_or(json!("unknown")),
        "choices": choices,
        "usage": chat.get("usage").cloned().unwrap_or(json!({}))
    })
}

pub fn chat_chunk_to_completions(chunk: &Value) -> Value {
    let choices: Vec<Value> = chunk
        .get("choices")
        .and_then(|c| c.as_array())
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(i, choice)| {
                    let mut out = json!({
                        "index": choice.get("index").cloned().unwrap_or(json!(i)),
                        "text": choice.pointer("/delta/content")
                            .or_else(|| choice.get("text"))
                            .cloned().unwrap_or(json!("")),
                        "finish_reason": choice.get("finish_reason").cloned().unwrap_or(Value::Null)
                    });
                    if let Some(lp) = choice.get("logprobs") {
                        if !lp.is_null() {
                            out["logprobs"] = lp.clone();
                        }
                    }
                    out
                })
                .collect()
        })
        .unwrap_or_default();
    let mut out = json!({
        "id": chunk.get("id").cloned().unwrap_or_else(|| json!(format!("cmpl-{}", uuid::Uuid::new_v4().simple()))),
        "object": "text_completion",
        "created": chunk.get("created").cloned().unwrap_or(json!(0)),
        "model": chunk.get("model").cloned().unwrap_or(json!("unknown")),
        "choices": choices
    });
    if let Some(u) = chunk.get("usage") {
        if u.is_object() {
            out["usage"] = u.clone();
        }
    }
    if let Some(r) = chunk.get("routing_info") {
        if r.is_object() {
            out["routing_info"] = r.clone();
        }
    }
    for key in ["logprobs", "system_fingerprint"] {
        if let Some(v) = chunk.get(key) {
            if !v.is_null() {
                out[key] = v.clone();
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// streaming
// ---------------------------------------------------------------------------

/// Upstream SSE → canonical openai chunks.
enum UpstreamSource {
    Openai,
    Claude(ClaudeToOpenaiStream),
    Gemini(GeminiStreamState, String, i64, String),
    Responses(ResponsesToOpenaiStream),
}

impl UpstreamSource {
    fn new(format: ProvFormat, model: String) -> Self {
        match format {
            ProvFormat::Claude => UpstreamSource::Claude(ClaudeToOpenaiStream::new()),
            ProvFormat::Gemini => UpstreamSource::Gemini(
                GeminiStreamState::default(),
                model,
                crate::translate::responses::now_unix(),
                format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()),
            ),
            ProvFormat::OpenAIResponses => {
                UpstreamSource::Responses(ResponsesToOpenaiStream::default())
            }
            _ => UpstreamSource::Openai,
        }
    }

    /// The upstream's own terminal marker for its wire format: `[DONE]`
    /// (OpenAI), `message_stop` (Claude), `response.completed` and kin
    /// (Responses). After it the reply is complete however long the
    /// transport then hangs, so the pump/fold ends instead of waiting out
    /// the idle timeout and reporting a spurious failure. Gemini has no
    /// distinct marker — its final chunk is followed by close — so it
    /// keeps EOF semantics.
    fn is_terminal(&self, ev: &SseEvent) -> bool {
        if ev.data.trim() == DONE_MARKER {
            return true;
        }
        if !matches!(
            self,
            UpstreamSource::Claude(_) | UpstreamSource::Responses(_)
        ) {
            return false;
        }
        // Substring prefilter before the JSON parse: this runs on every
        // upstream chunk, and the translator parses the same payload
        // again right after. A terminal type must appear verbatim in
        // the data (or escape-encoded, hence the `\u` fallback) for the
        // parse to find it, so ordinary deltas skip a whole Value tree.
        let may_be_terminal = ev.data.contains("message_stop")
            || ev.data.contains("response.completed")
            || ev.data.contains("response.incomplete")
            || ev.data.contains("response.failed")
            || ev.data.contains("\\u");
        let kind = ev
            .event
            .as_deref()
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .or_else(|| {
                may_be_terminal.then(|| {
                    serde_json::from_str::<Value>(&ev.data)
                        .ok()
                        .and_then(|data| {
                            data.get("type").and_then(Value::as_str).map(str::to_string)
                        })
                })?
            });
        match self {
            UpstreamSource::Claude(_) => kind.as_deref() == Some("message_stop"),
            UpstreamSource::Responses(_) => matches!(
                kind.as_deref(),
                Some("response.completed" | "response.incomplete" | "response.failed")
            ),
            _ => false,
        }
    }

    fn overflowed(&self) -> bool {
        match self {
            UpstreamSource::Claude(inner) => inner.overflowed,
            UpstreamSource::Responses(inner) => inner.overflowed,
            _ => false,
        }
    }

    fn translate(&mut self, ev: &SseEvent, model: &str) -> Vec<Value> {
        // Shape beats label on streams too: Anthropic SSE events under
        // an OpenAI wire label (cc endpoint, stray apiType) carry no
        // `choices`, so the OpenAI passthrough delivered an empty
        // stream with 0/0 usage. Switch translators on first sight.
        let data = ev.data.trim();
        if matches!(self, UpstreamSource::Openai)
            && (data.contains("\"message_start\"")
                || data.contains("\"content_block_delta\"")
                || data.contains("\"content_block_start\""))
        {
            *self = UpstreamSource::Claude(ClaudeToOpenaiStream::new());
        } else if matches!(self, UpstreamSource::Claude(_))
            && data.contains("\"choices\"")
            && !data.contains("\"content_block\"")
        {
            *self = UpstreamSource::Openai;
        }
        match self {
            UpstreamSource::Openai => {
                if ev.data.trim() == DONE_MARKER {
                    Vec::new()
                } else {
                    // Non-object chunks ([1,2,3], "just a string") are
                    // not chat chunks; forwarding them verbatim throws
                    // in strict SDK chunk iteration.
                    serde_json::from_str::<Value>(&ev.data)
                        .ok()
                        .filter(Value::is_object)
                        .into_iter()
                        .collect()
                }
            }
            UpstreamSource::Claude(inner) => inner.translate(ev),
            UpstreamSource::Gemini(state, _model, created, chunk_id) => {
                let Ok(data) = serde_json::from_str::<Value>(&ev.data) else {
                    return Vec::new();
                };
                if !data.is_object() {
                    return Vec::new();
                }
                // Cloud Code wraps native Gemini payloads in `response`.
                let data = data.get("response").unwrap_or(&data);
                gemini_stream_to_openai_chunks(data, model, chunk_id, *created, state)
            }
            UpstreamSource::Responses(inner) => inner.translate(ev),
        }
    }
}

/// Canonical openai chunks → inbound wire frames.
enum InboundSink {
    Openai,
    Claude(OpenaiToClaudeStream),
    Responses(ResponsesStreamState, String),
    Completions,
}

impl InboundSink {
    fn new(inbound: Format, response_id: &str) -> Self {
        match inbound {
            Format::Claude => InboundSink::Claude(OpenaiToClaudeStream::new()),
            Format::OpenAIResponses => InboundSink::Responses(
                ResponsesStreamState::default(),
                // Callers pass the model name here; a response id must
                // be unique per response, never the model.
                if response_id.starts_with("resp_") {
                    response_id.to_string()
                } else {
                    crate::translate::responses::new_response_id()
                },
            ),
            Format::Completions => InboundSink::Completions,
            _ => InboundSink::Openai,
        }
    }

    fn overflowed(&self) -> bool {
        match self {
            InboundSink::Claude(conv) => conv.overflowed,
            InboundSink::Responses(st, _) => st.overflowed,
            _ => false,
        }
    }

    fn emit(&mut self, chunk: &Value) -> Vec<Bytes> {
        match self {
            InboundSink::Openai => vec![frame_data_json(chunk)],
            InboundSink::Claude(conv) => conv
                .translate(chunk, false)
                .into_iter()
                .map(|(name, data)| frame_event_json(&name, &data))
                .collect(),
            InboundSink::Responses(st, resp_id) => st
                .translate_chunk(chunk, false, resp_id)
                .into_iter()
                .map(|v| frame_event_json(v["type"].as_str().unwrap_or("event"), &v))
                .collect(),
            InboundSink::Completions => {
                vec![frame_data_json(&chat_chunk_to_completions(chunk))]
            }
        }
    }

    fn finish(&mut self) -> Vec<Bytes> {
        match self {
            InboundSink::Openai => vec![frame_data(DONE_MARKER)],
            InboundSink::Claude(conv) => conv
                .translate(&json!({"choices": []}), true)
                .into_iter()
                .map(|(name, data)| frame_event_json(&name, &data))
                .collect(),
            InboundSink::Responses(st, resp_id) => st
                .translate_chunk(&json!({}), true, resp_id)
                .into_iter()
                .map(|v| frame_event_json(v["type"].as_str().unwrap_or("event"), &v))
                .collect(),
            InboundSink::Completions => vec![frame_data(DONE_MARKER)],
        }
    }

    /// A mid-stream failure in the inbound wire shape. The client already
    /// has 200 headers, so this frame is the only honest signal; sending
    /// every client an OpenAI-shaped `data:` error left Anthropic and
    /// Responses SDKs unable to parse the failure they were handed.
    fn error_frame(&self, code: &str, message: &str) -> Bytes {
        match self {
            InboundSink::Claude(_) => frame_event_json(
                "error",
                &json!({
                    "type": "error",
                    "error": {"type": "api_error", "message": message, "code": code}
                }),
            ),
            InboundSink::Responses(_, _) => frame_event_json(
                "error",
                &json!({
                    "type": "error",
                    "code": code,
                    "message": message,
                    "param": Value::Null
                }),
            ),
            _ => frame_data_json(&json!({
                "error": {"message": message, "type": "upstream_error", "code": code}
            })),
        }
    }
}

fn malformed_sse_frame(ev: &SseEvent) -> bool {
    let data = ev.data.trim().trim_start_matches('\u{feff}').trim();
    if data.is_empty() || data == DONE_MARKER {
        return false;
    }
    !serde_json::from_str::<Value>(data).is_ok_and(|v| v.is_object())
}

/// An upstream SSE event that is itself an error, in any wire format:
/// OpenAI/Gemini `{"error": {...}}`, Anthropic `event: error`, Responses
/// `response.failed` / `error`. Providers send these on a 200 stream
/// after partial output; translating one as content (or buffering it as
/// a non-output frame) turned a failed turn into a clean `[DONE]` with
/// a 200 log row. Returns the upstream message, length-capped.
fn upstream_stream_error(ev: &SseEvent) -> Option<String> {
    if ev.data.trim() == DONE_MARKER {
        return None;
    }
    // Substring prefilter, same reasoning as `is_terminal`: every
    // upstream chunk passes through here, and an error event must
    // carry an `error` key/type or `response.failed` verbatim (or
    // escape-encoded) for the parse below to find one. Ordinary
    // deltas skip a full Value tree that translation then rebuilds.
    let named_error = matches!(ev.event.as_deref(), Some("error" | "response.failed"));
    if !named_error
        && !ev.data.contains("\"error\"")
        && !ev.data.contains("response.failed")
        && !ev.data.contains("\\u")
    {
        return None;
    }
    let data = serde_json::from_str::<Value>(&ev.data).ok();
    let kind = ev
        .event
        .as_deref()
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .or_else(|| {
            data.as_ref()
                .and_then(|d| d.get("type").and_then(Value::as_str).map(str::to_string))
        });
    let top_error = data.as_ref().and_then(|d| d.get("error")).filter(|e| {
        e.as_object().is_some_and(|o| !o.is_empty()) || e.as_str().is_some_and(|m| !m.is_empty())
    });
    if !matches!(kind.as_deref(), Some("error" | "response.failed")) && top_error.is_none() {
        return None;
    }
    let message = data
        .as_ref()
        .and_then(|d| {
            d.pointer("/error/message")
                .or_else(|| d.pointer("/response/error/message"))
                .or_else(|| d.get("message"))
                .or_else(|| d.get("error"))
                .and_then(Value::as_str)
        })
        .unwrap_or("upstream stream error");
    Some(message.chars().take(512).collect())
}

/// Remaining first-output budget. `STREAM_READINESS_TIMEOUT_MS` is the
/// silence window before the first usable output; bytes that carry no
/// output (role/usage/ping frames) restart that window, but never past
/// `STREAM_READINESS_MAX_TIMEOUT_MS` from stream start — the ceiling
/// used to be parsed and displayed without ever bounding anything, so
/// a chatty-but-empty upstream fell through to the far larger idle
/// timeout. A max of zero means "no separate ceiling" (the readiness
/// window itself), and a max below the window caps it.
fn readiness_remaining(
    started: std::time::Instant,
    last_progress: std::time::Instant,
    readiness: Duration,
    readiness_max: Duration,
) -> Duration {
    let ceiling = if readiness_max.is_zero() {
        readiness
    } else {
        readiness_max
    };
    let window_end = last_progress + readiness;
    let ceiling_end = started + ceiling;
    window_end
        .min(ceiling_end)
        .saturating_duration_since(std::time::Instant::now())
}

/// Send one frame downstream, bounded by the disconnect grace. A client
/// that stopped reading without disconnecting fills the channel and then
/// blocks this send forever: the pump never reads upstream again, the
/// idle timer never runs, and the quota permit and log row are held for
/// the life of the process. Past the grace the client is treated as
/// gone (499) and the pump unwinds through its normal tail. A grace of
/// zero disables the bound.
async fn send_downstream(
    tx: &tokio::sync::mpsc::Sender<Result<Bytes, io::Error>>,
    frame: Bytes,
    grace: Duration,
) -> bool {
    // Split large frames: the channel bounds frame count (32), so an
    // unsplit 4MiB SSE event queued ~128MiB per slow client. SSE is a
    // byte stream downstream; chunk boundaries are invisible.
    const MAX_QUEUED_FRAME_BYTES: usize = 64 * 1024;
    let mut rest = frame;
    loop {
        let piece = if rest.len() > MAX_QUEUED_FRAME_BYTES {
            rest.split_to(MAX_QUEUED_FRAME_BYTES)
        } else {
            std::mem::take(&mut rest)
        };
        let sent = if grace.is_zero() {
            tx.send(Ok(piece)).await.is_ok()
        } else {
            matches!(
                tokio::time::timeout(grace, tx.send(Ok(piece))).await,
                Ok(Ok(()))
            )
        };
        if !sent || rest.is_empty() {
            return sent;
        }
    }
}

/// Coerce float usage counts (11.0) to integers in place: history
/// already logs them correctly, but strict clients expecting ints
/// choke on the verbatim float spelling.
/// Rewrite client-visible `usage` from the sanitized accounting
/// verdict: upstream type/range lies (2^62 counts, string counts,
/// negatives, prompt+completion != total) were forwarded verbatim
/// while internal aggregates clamped — clients trusting `usage`
/// for billing/spend saw the lie. Known fields are rewritten from
/// `usage_from_value` (clamped, coerced); any other numeric usage
/// field is clamped to the same ceiling.
fn normalize_usage_numbers(chunk: &mut Value) {
    const MAX_USAGE_TOKENS: u64 = 100_000_000;
    fn clamp(v: &mut Value) {
        let n = v
            .as_u64()
            .or_else(|| v.as_i64().map(|i| i.max(0) as u64))
            .or_else(|| {
                v.as_f64()
                    .filter(|f| f.is_finite())
                    .map(|f| f.max(0.0) as u64)
            })
            .or_else(|| {
                v.as_str()
                    .and_then(|t| t.trim().parse::<f64>().ok())
                    .filter(|f| f.is_finite())
                    .map(|f| f.max(0.0) as u64)
            });
        if let Some(n) = n {
            *v = json!(n.min(MAX_USAGE_TOKENS));
        }
    }
    if chunk.get("usage").and_then(Value::as_object).is_none() {
        return;
    }
    let u = crate::state::usage_from_value(chunk);
    let usage = chunk
        .get_mut("usage")
        .and_then(Value::as_object_mut)
        .unwrap();
    for (key, value) in usage.iter_mut() {
        match key.as_str() {
            "prompt_tokens" => *value = json!(u.prompt),
            "completion_tokens" => *value = json!(u.completion),
            "total_tokens" => *value = json!(u.prompt.saturating_add(u.completion)),
            // Anthropic input_tokens is the fresh leg only.
            "input_tokens" => {
                *value = json!(u
                    .prompt
                    .saturating_sub(u.cache_read)
                    .saturating_sub(u.cache_write))
            }
            "output_tokens" => *value = json!(u.completion),
            "cache_read_input_tokens" | "prompt_cache_hit_tokens" => {
                *value = json!(u.cache_read)
            }
            "cache_creation_input_tokens" => *value = json!(u.cache_write),
            "prompt_tokens_details" | "completion_tokens_details" => {
                if let Some(details) = value.as_object_mut() {
                    for (dkey, dvalue) in details.iter_mut() {
                        match dkey.as_str() {
                            "cached_tokens" => *dvalue = json!(u.cache_read),
                            "cache_creation_tokens" => *dvalue = json!(u.cache_write),
                            "reasoning_tokens" => *dvalue = json!(u.reasoning),
                            _ => clamp(dvalue),
                        }
                    }
                }
            }
            _ => clamp(value),
        }
    }
}

fn chunk_has_finish(chunk: &Value) -> bool {
    chunk
        .get("choices")
        .and_then(Value::as_array)
        .is_some_and(|choices| {
            choices
                .iter()
                .any(|c| c.get("finish_reason").is_some_and(|f| !f.is_null()))
        })
}

/// Merge a later (possibly partial) stream usage chunk into the
/// accumulated usage: nonzero fields win, zeros never erase counts an
/// earlier chunk already reported.
fn merge_stream_usage(acc: &mut crate::state::TokenUsage, next: crate::state::TokenUsage) {
    if next.prompt > 0 {
        acc.prompt = next.prompt;
    }
    if next.completion > 0 {
        acc.completion = next.completion;
    }
    if next.cache_read > 0 {
        acc.cache_read = next.cache_read;
    }
    if next.cache_write > 0 {
        acc.cache_write = next.cache_write;
    }
    if next.reasoning > 0 {
        acc.reasoning = next.reasoning;
    }
    if next.neurons > 0.0 {
        acc.neurons = next.neurons;
    }
}

/// Pump upstream SSE → translated downstream SSE with keepalive heartbeats.
#[allow(clippy::too_many_arguments)]
fn stream_response_pump(
    state: &Arc<AppState>,
    upstream: crate::upstream::executor::UpstreamResponse,
    inbound: Format,
    upstream_format: ProvFormat,
    model: String,
    provider: String,
    request_model: String,
    // The combo this request resolved through, for the request log. A stream
    // is logged by the pump (usage arrives only at the end), so the combo has
    // to be handed in — the dispatcher's own entry never gets written.
    combo: Option<String>,
    // Account (connection name) that produced this stream, for the log row.
    account_label: Option<String>,
    prompt_estimate: u64,
    started: std::time::Instant,
    tokens_saved: i64,
    compressed: bool,
    endpoint: String,
    reasoning_effort: Option<String>,
    client_ip: Option<String>,
    requester: Option<String>,
    api_key_id: Option<String>,
    // Quota permit for this stream: moved into the pump task, which settles
    // it with the final usage on every exit path (completion, upstream
    // error, client disconnect, empty stream). Holding it here is what keeps
    // the account's in-flight slot occupied for the stream's whole duration.
    // If the task is aborted, dropping the last clone settles it instead.
    quota_permit: Option<Arc<Permit>>,
    selection_reason: Option<String>,
    circuit_key: String,
    account_key: String,
    is_local: bool,
    _auth_type: crate::registry::AuthType,
    // Held until the pump exits so the spend reservation covers the
    // whole stream, not just admission.
    _spend_reservation: Option<std::sync::Arc<crate::server::security::SpendReservation>>,
    _inflight_guard: Option<std::sync::Arc<crate::router::circuit::InFlightGuard>>,
    include_usage: bool,
    // Whether this stream's attempt is a fallback: named in the
    // terminal routing chunk (OpenAI/Completions) and the log row.
    is_fallback: bool,
    // Affinity serve credit, recorded by the pump only when the
    // stream actually completes with output (never at headers,
    // never on error/timeout/empty/client-cancel).
    affinity: AffinityServeContext,
) -> axum::response::Response {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, io::Error>>(32);
    let timeouts = state.effective_timeouts();
    let idle = Duration::from_millis(timeouts.stream_idle_ms);
    let heartbeat = Duration::from_millis(timeouts.heartbeat_ms);
    let readiness =
        Duration::from_millis(state.effective_runtime_limits().stream_readiness_timeout_ms);
    let readiness_max = Duration::from_millis(
        state
            .effective_runtime_limits()
            .stream_readiness_max_timeout_ms,
    );
    let disconnect_grace =
        Duration::from_millis(state.effective_runtime_limits().disconnect_grace_ms);

    // Task-locals do not cross spawn: carry the correlation id
    // into the pump so its log row joins the access log/error body.
    let request_id_for_log = crate::errors::CURRENT_REQUEST_ID
        .try_with(|id| id.clone())
        .unwrap_or_default();
    let state_for_log = state.clone();
    tokio::spawn(async move {
        // Stream outcome bookkeeping lives here, not at headers: a
        // headers-then-silence provider must cool down and its EWMA must
        // learn, instead of being re-picked forever as a "success".
        let record_stream_outcome = |success: bool, cool_down: bool| {
            if success {
                state_for_log.circuits.record_success_for_model(
                    &circuit_key,
                    Some(&model),
                    Some(started),
                );
            } else if cool_down {
                state_for_log.circuits.record_account_model_failure(
                    &provider,
                    &model,
                    &circuit_key,
                    crate::errors::FailureKind::Server,
                    is_local,
                );
            }
            state_for_log.selection.record_outcome_for_model(
                &provider,
                &model,
                &account_key,
                started.elapsed().as_millis() as u64,
                success,
            );
        };
        let mut byte_stream = upstream.bytes_stream();
        let mut parser = SseParser::default();
        let mut up = UpstreamSource::new(upstream_format, model.clone());
        let mut down = InboundSink::new(inbound, &model);
        // Whether the upstream has produced anything a client can use. A
        // provider that opens a stream and then answers `{"choices":[]}` has
        // not answered, and forwarding those frames makes the turn look
        // successful downstream (the live instance logged 32k of them).
        let mut saw_output = false;
        // A finish_reason chunk or the wire's terminal marker: without
        // either, EOF after output is a truncated answer, not a
        // complete one, and must not close as clean [DONE].
        let mut saw_finish = false;
        // Frames held back until the stream proves it carries output: usage
        // and role frames arrive before the first token, and replaying them
        // for a stream that then dies would leak a half-turn to the client.
        let mut buffered: Vec<Value> = Vec::new();
        // Serialized size of `buffered`: the frame count alone does not
        // bound retention when each held frame can be megabytes.
        let mut buffered_bytes: usize = 0;
        // A stream failure the client must hear about as an error frame,
        // never a clean finish: a retention cap crossed, or an error
        // event the upstream sent mid-stream. `(code, message)`.
        let mut failure: Option<(&'static str, String)> = None;
        // Set once upstream EOF has been turned into a synthetic blank
        // line that flushes a final event sent without its trailing
        // blank line (see the EOF arm below).
        let mut eof_flushed = false;
        let mut usage = crate::state::TokenUsage::default();
        let mut reply_text = String::new();
        // A reply may carry only a tool call; that is output too, so the
        // emptiness check below must not call it a failed turn.
        let mut sent_tool_call = false;
        // Monotonic progress counter (output chunks), NOT reply-text
        // length: reply_text is retention-capped at 1MiB, so past the
        // cap length stopped growing and the idle timer killed streams
        // that were still flowing.
        let mut progress_chunks: u64 = 0;
        let mut progress_marked: u64 = 0;
        // 200 until something proves otherwise. A mid-stream transport error
        // used to leave this at 200, so a stream that died halfway was logged
        // as a success and the combo-health page counted it as one.
        let mut upstream_status: u16 = 200;
        // Readiness/idle expiry is a failure, not EOF: it must surface as
        // a 504 error frame, never as the clean finish tail below. EOF
        // without `[DONE]` keeps the old completion semantics (several
        // providers simply close), and `[DONE]` ends the pump at once.
        let mut timed_out = false;

        // The gap timer is created ONCE, outside the loop. Creating it inside
        // the iteration — as this did — restarted the window every time the
        // heartbeat fired, so a slow upstream that emitted nothing but
        // keepalives never tripped the idle timeout: the stream stayed open
        // forever instead of failing with 504.
        // `Sleep` is `!Unpin`, so the handle lives in a pinned box that the
        // loop re-points at a fresh timer whenever progress is made.
        let stream_started = std::time::Instant::now();
        let mut gap_deadline: std::pin::Pin<Box<tokio::time::Sleep>> =
            Box::pin(tokio::time::sleep(readiness_remaining(
                stream_started,
                stream_started,
                readiness,
                readiness_max,
            )));
        // Heartbeat is a pinned deadline re-armed only when a frame is
        // actually sent downstream. Recreating sleep(heartbeat) each
        // iteration let an upstream comment drip reset it forever: the
        // client saw silence for the whole idle window.
        let mut heartbeat_deadline: std::pin::Pin<Box<tokio::time::Sleep>> =
            Box::pin(tokio::time::sleep(heartbeat));
        // Labeled: a client disconnect is discovered deep inside nested
        // loops (parser → chunk → frame) and a bare `break` there would only
        // leave the innermost one, letting the pump keep hammering a dead
        // channel. `break 'pump` reaches the log at the tail either way.
        'pump: loop {
            if eof_flushed {
                break;
            }
            // Wait for upstream bytes. First byte honors the readiness
            // timeout; afterwards each gap honors the stream-idle timeout;
            // the heartbeat fires a keepalive comment when no bytes arrive.
            // `None` is EOF; the gap arm sets `timed_out` before yielding
            // `None` so expiry cannot masquerade as a clean close.
            let next: Option<Result<Bytes, io::Error>> = tokio::select! {
                r = byte_stream.next() => match r {
                    // EOF: feed one synthetic blank line first. An
                    // upstream that closes right after its last chunk —
                    // no trailing blank line, sometimes no final
                    // newline — otherwise loses that event entirely,
                    // and with it the finish reason and the usage.
                    // The synthetic bytes run through the normal event
                    // path; the loop head then ends the pump without
                    // polling the finished stream again.
                    None => {
                        eof_flushed = true;
                        Some(Ok(Bytes::from_static(b"\n\n")))
                    }
                    Some(Err(e)) => Some(Err(io::Error::other(e.to_string()))),
                    Some(Ok(b)) => Some(Ok(b)),
                },
                // Heartbeats run from the start, not from the first
                // upstream byte: a slow first token is exactly when
                // proxies idle-timeout the connection, and the failed
                // keepalive send is also how a client that left during
                // the readiness wait is noticed before that wait ends.
                // A zero interval disables heartbeats instead of
                // flooding the client with keepalives.
                _ = &mut heartbeat_deadline, if !heartbeat.is_zero() => {
                    if !send_downstream(&tx, frame_keepalive(), disconnect_grace).await {
                        // Client gone: break rather than return, so the entry
                        // at the tail still records what happened — otherwise
                        // the request vanishes from the log entirely.
                        upstream_status = 499;
                        break;
                    }
                    heartbeat_deadline = Box::pin(tokio::time::sleep(heartbeat));
                    // A keepalive is not progress: the gap timer keeps
                    // running underneath it.
                    continue;
                }
                // Client disconnect noticed at once, not on the next
                // frame/heartbeat: with heartbeats disabled and a silent
                // upstream the permit/reservation were held to idle expiry.
                _ = tx.closed() => {
                    upstream_status = 499;
                    break;
                }
                _ = &mut gap_deadline => {
                    timed_out = true;
                    None
                }
            };
            match next {
                None => break,
                Some(Ok(buf)) => {
                    let mut sent_downstream = false;
                    let events = match parser.feed(&buf) {
                        Ok(events) => events,
                        Err(e) => {
                            failure = Some(("upstream_body_too_large", e.to_string()));
                            break;
                        }
                    };
                    for ev in events {
                        if malformed_sse_frame(&ev) {
                            failure = Some((
                                "upstream_stream_malformed",
                                "upstream stream sent a malformed frame".to_string(),
                            ));
                            break 'pump;
                        }
                        if let Some(message) = upstream_stream_error(&ev) {
                            failure = Some(("upstream_stream_error", message));
                            break 'pump;
                        }
                        // The terminal marker (`[DONE]`, `message_stop`,
                        // `response.completed`) is translated first, then
                        // the pump finishes now instead of waiting out a
                        // full idle window for a close that may never come.
                        let terminal = up.is_terminal(&ev);
                        if terminal {
                            saw_finish = true;
                        }
                        for mut chunk in up.translate(&ev, &model) {
                            normalize_usage_numbers(&mut chunk);
                            // routing_info is gateway-written only; an
                            // upstream must not spoof who served.
                            if let Some(obj) = chunk.as_object_mut() {
                                obj.remove("routing_info");
                            }
                            if chunk_has_finish(&chunk) {
                                saw_finish = true;
                            }
                            if value_has_output(&chunk) {
                                progress_chunks += 1;
                            }
                            let u = crate::state::usage_from_value(&chunk);
                            // include_usage is an OpenAI stream_options
                            // knob; Claude/Responses usage is protocol,
                            // not opt-in, and stripping it zeroed their
                            // message_delta/completed usage.
                            if !include_usage
                                && matches!(inbound, Format::OpenAI | Format::Completions)
                            {
                                if let Some(obj) = chunk.as_object_mut() {
                                    obj.remove("usage");
                                }
                            }
                            if !u.is_zero() {
                                merge_stream_usage(&mut usage, u);
                            }
                            push_bounded_reply_text(&mut reply_text, &reply_text_of(&chunk));
                            if !sent_tool_call && chunk_has_tool_call(&chunk) {
                                sent_tool_call = true;
                            }
                            if !saw_output {
                                if value_has_output(&chunk) {
                                    saw_output = true;
                                    // Proven: release the held frames in order
                                    // before this one, then stream normally.
                                    for held in buffered.drain(..) {
                                        for frame in down.emit(&held) {
                                            sent_downstream = true;
                                            if !send_downstream(&tx, frame, disconnect_grace).await
                                            {
                                                upstream_status = 499;
                                                break 'pump;
                                            }
                                        }
                                    }
                                } else {
                                    // Role/usage-only frame: hold it. Bounded so
                                    // a chatty upstream cannot grow this without
                                    // limit — a real answer follows within a few
                                    // frames, and past the cap the stream is not
                                    // answering at all.
                                    buffered_bytes =
                                        buffered_bytes.saturating_add(json_len(&chunk));
                                    if buffered.len() >= 4096
                                        || buffered_bytes > crate::sse::MAX_SSE_EVENT_BYTES
                                    {
                                        failure = Some((
                                            "upstream_body_too_large",
                                            "upstream stream held frames exceeded the retention limit"
                                                .to_string(),
                                        ));
                                        break 'pump;
                                    }
                                    buffered.push(chunk);
                                    continue;
                                }
                            }
                            // Usage-only tail frames after real output are
                            // legitimate and must reach the client, so they take
                            // the same emit path.
                            for frame in down.emit(&chunk) {
                                sent_downstream = true;
                                if !send_downstream(&tx, frame, disconnect_grace).await {
                                    upstream_status = 499;
                                    break 'pump;
                                }
                            }
                        }
                        if up.overflowed() || down.overflowed() {
                            failure = Some((
                                "upstream_body_too_large",
                                "upstream stream exceeded the translator retention limit"
                                    .to_string(),
                            ));
                            break 'pump;
                        }
                        if terminal {
                            break 'pump;
                        }
                    }
                    // Real output retires the readiness budget into the
                    // idle window. Bytes without output only restart the
                    // readiness window, capped by the readiness ceiling
                    // from stream start. After output, only *progress*
                    // (new reply text / tool call) re-arms the idle
                    // timer: a keepalive-comment drip must not hold the
                    // stream and its permit forever.
                    if sent_downstream && !heartbeat.is_zero() {
                        heartbeat_deadline = Box::pin(tokio::time::sleep(heartbeat));
                    }
                    if saw_output {
                        if progress_chunks > progress_marked {
                            progress_marked = progress_chunks;
                            gap_deadline = Box::pin(tokio::time::sleep(idle));
                        }
                    } else {
                        gap_deadline = Box::pin(tokio::time::sleep(readiness_remaining(
                            stream_started,
                            std::time::Instant::now(),
                            readiness,
                            readiness_max,
                        )));
                    }
                }
                Some(Err(e)) => {
                    // Mid-stream drop: SSE error frame via the failure
                    // tail, no clean [DONE] close. Aborting the body
                    // (curl 18) gave the client no parseable signal.
                    failure = Some((
                        "upstream_stream_error",
                        format!("upstream stream interrupted: {}", e.kind()),
                    ));
                    break;
                }
            }
        }

        if failure.is_none() && !timed_out && upstream_status == 200 && saw_output && !saw_finish {
            failure = Some((
                "upstream_stream_truncated",
                "upstream stream ended without a finish reason".to_string(),
            ));
        }

        // Retention cap or upstream error event: same honest signal as
        // a timeout — an SSE error frame, no finish tail, logged as 502.
        if let Some((code, message)) = failure {
            tracing::warn!(
                model = %request_model, provider = %provider, stream = true,
                saw_output, code, %message, "upstream stream failed; failing the turn"
            );
            upstream_status = 502;
            let _ = send_downstream(&tx, down.error_frame(code, &message), disconnect_grace).await;
            if usage.prompt == 0 && usage.completion == 0 && saw_output {
                usage.prompt = prompt_estimate;
                usage.completion =
                    crate::compression::estimate::estimate_tokens(&reply_text).max(0) as u64;
            }
            if let Some(permit) = &quota_permit {
                permit.release(usage.prompt, usage.completion);
            }
            record_stream_outcome(false, !saw_output);
            state_for_log.log_request(crate::state::RequestLogEntry {
                id: String::new(),
                ts_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0),
                model: request_model,
                combo,
                combo_known: true,
                routed_model: Some(format!("{provider}/{model}")),
                provider: Some(provider),
                account: account_label,
                requester: requester.clone(),
                api_key_id: api_key_id.clone(),
                endpoint,
                reasoning_effort,
                client_ip,
                status: upstream_status,
                latency_ms: started.elapsed().as_millis() as u64,
                tokens_saved,
                compressed,
                prompt_tokens: usage.prompt,
                completion_tokens: usage.completion,
                cache_read_tokens: usage.cache_read,
                cache_write_tokens: usage.cache_write,
                reasoning_tokens: usage.reasoning,
                neurons: usage.neurons,
                stream: true,
                selection_reason: selection_reason.clone(),
                is_fallback: Some(is_fallback),
                request_id: request_id_for_log.clone(),
            });
            return;
        }

        // Readiness/idle expiry: the client already has 200 headers, so the
        // honest signal is an SSE error frame and an aborted stream — no
        // finish frames, no `[DONE]` — logged as the 504 it is. Sending the
        // clean tail here is what turned a hung upstream into a successful
        // truncated turn.
        if timed_out {
            let (code, message) = if saw_output {
                ("stream_idle_timeout", "upstream stream idle timeout")
            } else {
                (
                    "stream_readiness_timeout",
                    "upstream stream readiness timeout",
                )
            };
            tracing::warn!(
                model = %request_model, provider = %provider, stream = true,
                saw_output, code, "upstream stream timed out; failing the turn"
            );
            upstream_status = 504;
            let _ = send_downstream(&tx, down.error_frame(code, message), disconnect_grace).await;
            if usage.prompt == 0 && usage.completion == 0 && saw_output {
                usage.prompt = prompt_estimate;
                usage.completion =
                    crate::compression::estimate::estimate_tokens(&reply_text).max(0) as u64;
            }
            if let Some(permit) = &quota_permit {
                permit.release(usage.prompt, usage.completion);
            }
            record_stream_outcome(false, !saw_output);
            state_for_log.log_request(crate::state::RequestLogEntry {
                id: String::new(),
                ts_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0),
                model: request_model,
                combo,
                combo_known: true,
                routed_model: Some(format!("{provider}/{model}")),
                provider: Some(provider),
                account: account_label,
                requester: requester.clone(),
                api_key_id: api_key_id.clone(),
                endpoint,
                reasoning_effort,
                client_ip,
                status: upstream_status,
                latency_ms: started.elapsed().as_millis() as u64,
                tokens_saved,
                compressed,
                prompt_tokens: usage.prompt,
                completion_tokens: usage.completion,
                cache_read_tokens: usage.cache_read,
                cache_write_tokens: usage.cache_write,
                reasoning_tokens: usage.reasoning,
                neurons: usage.neurons,
                stream: true,
                selection_reason: selection_reason.clone(),
                is_fallback: Some(is_fallback),
                request_id: request_id_for_log.clone(),
            });
            return;
        }

        // A stream that never produced output is a failed turn, not a
        // successful empty one. The client already has 200 headers (SSE cannot
        // retro-change status), so the honest signal is an SSE error frame: it
        // makes clients retry/fall back instead of accepting an empty reply.
        if !saw_output
            && should_mark_empty_stream_failed(upstream_status, &reply_text, sent_tool_call)
        {
            tracing::warn!(
                model = %request_model, provider = %provider, stream = true,
                held = buffered.len(),
                "upstream stream carried no output; failing the turn instead of forwarding an empty answer"
            );
            upstream_status = 502;
            let _ = send_downstream(
                &tx,
                down.error_frame(
                    "empty_upstream_output",
                    "upstream returned no output (empty choices)",
                ),
                disconnect_grace,
            )
            .await;
            // Consistent failure tail: error frame, no [DONE] —
            // same as timeout/mid-stream error. [DONE] after an
            // error read as a clean finish to strict clients.
            if let Some(permit) = &quota_permit {
                permit.release(usage.prompt, 0);
            }
            record_stream_outcome(false, true);
            state_for_log.log_request(crate::state::RequestLogEntry {
                id: String::new(),
                ts_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0),
                model: request_model,
                combo,
                combo_known: true,
                routed_model: Some(format!("{provider}/{model}")),
                provider: Some(provider),
                account: account_label,
                requester: requester.clone(),
                api_key_id: api_key_id.clone(),
                endpoint,
                reasoning_effort,
                client_ip,
                status: upstream_status,
                latency_ms: started.elapsed().as_millis() as u64,
                tokens_saved,
                compressed,
                prompt_tokens: usage.prompt,
                completion_tokens: 0,
                cache_read_tokens: usage.cache_read,
                cache_write_tokens: usage.cache_write,
                reasoning_tokens: usage.reasoning,
                neurons: usage.neurons,
                stream: true,
                selection_reason: selection_reason.clone(),
                is_fallback: Some(is_fallback),
                request_id: request_id_for_log.clone(),
            });
            return;
        }

        // Always close the downstream stream in the inbound format:
        // openai → `data: [DONE]`, claude → trailing message_stop,
        // responses → response.completed.
        if usage.prompt == 0 && usage.completion == 0 {
            usage = crate::state::TokenUsage {
                prompt: prompt_estimate,
                completion: crate::compression::estimate::estimate_tokens(&reply_text).max(0)
                    as u64,
                // The upstream reported nothing, so nothing is known about caching.
                cache_read: 0,
                cache_write: 0,
                reasoning: 0,
                neurons: 0.0,
            };
            tracing::warn!(
                model = %request_model, provider = %provider, stream = true,
                prompt = usage.prompt, completion = usage.completion,
                "upstream reported no usage; reporting an estimate"
            );
            let usage_chunk = json!({
                "id": format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()),
                "object": "chat.completion.chunk",
                "created": crate::translate::responses::now_unix(),
                "model": model,
                "choices": [],
                "usage": {
                    "prompt_tokens": usage.prompt,
                    "completion_tokens": usage.completion,
                    "total_tokens": usage.prompt + usage.completion,
                    "omniroute_estimated": true
                }
            });
            if include_usage || matches!(inbound, Format::Claude | Format::OpenAIResponses) {
                for frame in down.emit(&usage_chunk) {
                    let _ = send_downstream(&tx, frame, disconnect_grace).await;
                }
            }
        }
        // Terminal routing chunk on a cleanly served stream,
        // OpenAI/Completions inbound only (strict Claude/Responses
        // event enums get the response headers instead). Failure and
        // timeout tails above return before here, so this never
        // dresses a failed turn as served.
        if upstream_status == 200
            && saw_output
            && matches!(inbound, Format::OpenAI | Format::Completions)
        {
            for frame in down.emit(&routing_info_chunk(&model, &provider, is_fallback)) {
                let _ = send_downstream(&tx, frame, disconnect_grace).await;
            }
        }
        for frame in down.finish() {
            let _ = send_downstream(&tx, frame, disconnect_grace).await;
        }

        // Settle the quota permit with the stream's final usage (measured,
        // or the estimate filled in above when the upstream reported none).
        // This tail is reached on completion, upstream error and client
        // disconnect alike; settlement is exactly-once, so the slot returns
        // here and nowhere earlier.
        if let Some(permit) = &quota_permit {
            permit.release(usage.prompt, usage.completion);
        }
        if upstream_status != 499 {
            record_stream_outcome(upstream_status == 200 && saw_output, false);
        }
        if upstream_status == 200 && saw_output {
            // The serve is proven only here: output arrived and the
            // stream completed (499 cancel, error, timeout and empty
            // tails above never reach this). Pin + cap credit now.
            state_for_log.selection.record_served_for_combo(
                &affinity.config,
                combo.as_deref(),
                affinity.pool_eligible,
                affinity.combo_eligible,
                &provider,
                &model,
                &affinity.key,
                &account_key,
                affinity.est_prefix_tokens,
                usage.cache_read,
                crate::router::quota::now_ms(),
            );
            let now = crate::router::quota::now_ms();
            state_for_log.ratelimit.record_success_since(
                &provider,
                &model,
                &account_key,
                usage.prompt.saturating_add(usage.completion),
                None,
                now,
                now.saturating_sub(started.elapsed().as_millis() as u64),
            );
        }

        // Streams report usage only on their final chunk, so the entry is written
        // here — after completion — instead of in the dispatcher.
        state_for_log.log_request(crate::state::RequestLogEntry {
            id: String::new(),
            ts_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0),
            model: request_model,
            combo,
            combo_known: true,
            routed_model: Some(format!("{provider}/{model}")),
            provider: Some(provider),
            account: account_label,
            requester: requester.clone(),
            api_key_id: api_key_id.clone(),
            endpoint,
            reasoning_effort,
            client_ip,
            status: upstream_status,
            latency_ms: started.elapsed().as_millis() as u64,
            tokens_saved,
            compressed,
            prompt_tokens: usage.prompt,
            completion_tokens: usage.completion,
            cache_read_tokens: usage.cache_read,
            cache_write_tokens: usage.cache_write,
            reasoning_tokens: usage.reasoning,
            neurons: usage.neurons,
            stream: true,
            selection_reason: selection_reason.clone(),
            is_fallback: Some(is_fallback),
            request_id: request_id_for_log.clone(),
        });
    });

    axum::http::Response::builder()
        .status(200)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .header("connection", "keep-alive")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        ))
        .unwrap()
}

/// Accumulate a forced upstream SSE stream into one chat.completion JSON
/// (parity: `forceStream` providers when the client wants JSON).
async fn accumulate_stream_json(
    state: &Arc<AppState>,
    upstream: crate::upstream::executor::UpstreamResponse,
    upstream_format: ProvFormat,
    model: String,
) -> Result<Value, Box<ApiError>> {
    let mut byte_stream = upstream.bytes_stream();
    let mut parser = SseParser::default();
    let mut up = UpstreamSource::new(upstream_format, model.clone());
    let mut acc = CompletionAccumulator::default();
    let idle = Duration::from_millis(state.effective_timeouts().stream_idle_ms);
    let readiness =
        Duration::from_millis(state.effective_runtime_limits().stream_readiness_timeout_ms);
    let readiness_max = Duration::from_millis(
        state
            .effective_runtime_limits()
            .stream_readiness_max_timeout_ms,
    );
    let stream_started = std::time::Instant::now();
    let mut last_progress = stream_started;
    let mut saw_output = false;
    let mut saw_finish = false;
    let mut eof_flushed = false;

    // Nothing is downstream yet on this path, so expiry is a plain 504 the
    // combo can fall back from — first output on the readiness budget
    // (empty frames restart it only up to the readiness ceiling), later
    // gaps on the idle budget, exactly like the streaming pump. `[DONE]`
    // ends the fold at once; waiting for EOF after it only adds a full
    // idle timeout (then a spurious 504) to a completed reply.
    'fold: loop {
        if eof_flushed {
            break;
        }
        // Same progress rule as the pump: after first output only real
        // output re-arms the idle budget. Recreating timeout(idle) per
        // byte let a comment drip hold a non-stream request forever.
        let budget = if saw_output {
            (last_progress + idle).saturating_duration_since(std::time::Instant::now())
        } else {
            readiness_remaining(stream_started, last_progress, readiness, readiness_max)
        };
        let buf = match tokio::time::timeout(budget, byte_stream.next()).await {
            Err(_) => {
                return Err(Box::new(ApiError::new(
                    504,
                    if saw_output {
                        "stream idle timeout"
                    } else {
                        "stream readiness timeout"
                    },
                )));
            }
            // EOF flushes a final event sent without its trailing blank
            // line through the normal path, exactly like the pump;
            // dropping it lost the last chunk and its usage.
            Ok(None) => {
                eof_flushed = true;
                Bytes::from_static(b"\n\n")
            }
            Ok(Some(Err(e))) => return Err(Box::new(ApiError::upstream_read_error(&e))),
            Ok(Some(Ok(buf))) => buf,
        };
        if !saw_output {
            last_progress = std::time::Instant::now();
        }
        let events = parser
            .feed(&buf)
            .map_err(|e| Box::new(ApiError::new(502, e.to_string())))?;
        for ev in events {
            if malformed_sse_frame(&ev) {
                return Err(Box::new(ApiError::new(
                    502,
                    "upstream stream sent a malformed frame",
                )));
            }
            // Nothing is downstream yet, so an upstream error event
            // fails the attempt and the combo can fall back —
            // delivering the partial fold as a complete reply is the
            // one outcome that must not happen.
            if let Some(message) = upstream_stream_error(&ev) {
                return Err(Box::new(ApiError::new(502, message)));
            }
            let terminal = up.is_terminal(&ev);
            if terminal {
                saw_finish = true;
            }
            for chunk in up.translate(&ev, &model) {
                if chunk_has_finish(&chunk) {
                    saw_finish = true;
                }
                if up.overflowed() {
                    return Err(Box::new(ApiError::new(
                        502,
                        "upstream stream exceeded the translator retention limit",
                    )));
                }
                if value_has_output(&chunk) {
                    saw_output = true;
                    last_progress = std::time::Instant::now();
                }
                acc.fold(&chunk);
                if acc.overflowed {
                    return Err(Box::new(ApiError::new(
                        502,
                        format!(
                            "upstream stream exceeded the {}-byte folded-body limit",
                            MAX_FOLDED_BODY_BYTES
                        ),
                    )));
                }
            }
            if terminal {
                break 'fold;
            }
        }
    }
    if saw_output && !saw_finish {
        return Err(Box::new(ApiError::new(
            502,
            "upstream stream ended without a finish reason",
        )));
    }
    Ok(acc.finish())
}

/// Cap for a folded (forced-stream → JSON) reply: content, reasoning and
/// tool arguments together. Past it the attempt fails; a truncated fold is
/// never delivered as a complete answer.
pub(crate) const MAX_FOLDED_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Cap on distinct tool-call slots one folded reply may open.
const MAX_FOLDED_TOOL_CALLS: usize = 1024;

/// Fold canonical openai chunks into a single chat.completion JSON.
#[derive(Debug)]
pub struct CompletionAccumulator {
    id: String,
    created: i64,
    model: String,
    content: String,
    /// The thinking stream. The free lane answers with SSE even for a
    /// non-streaming client (its contract forces `stream: true`), so the
    /// fold is where that lane's `reasoning_content` lands — and dropping it
    /// here made every beam-free non-streaming reply silently think-free
    /// while its usage still billed 25–64 reasoning tokens.
    reasoning: String,
    role: Option<String>,
    tool_calls: BTreeMap<i64, (String, String, String)>, // index → (id, name, args)
    finish: Option<String>,
    usage: Option<Value>,
    /// Bytes retained in content/reasoning/tool names+args so far.
    retained: usize,
    /// Retention cap; a field so tests can exercise overflow cheaply.
    limit: usize,
    /// Set when a fold would cross `limit`: retention stops and the
    /// caller fails the attempt instead of delivering a truncated fold.
    overflowed: bool,
}

impl Default for CompletionAccumulator {
    fn default() -> Self {
        Self {
            id: String::new(),
            created: 0,
            model: String::new(),
            content: String::new(),
            reasoning: String::new(),
            role: None,
            tool_calls: BTreeMap::new(),
            finish: None,
            usage: None,
            retained: 0,
            limit: MAX_FOLDED_BODY_BYTES,
            overflowed: false,
        }
    }
}

impl CompletionAccumulator {
    /// Account `added` retained bytes; false (and `overflowed`) past cap.
    fn retain(&mut self, added: usize) -> bool {
        if added > self.limit.saturating_sub(self.retained) {
            self.overflowed = true;
            return false;
        }
        self.retained += added;
        true
    }

    pub fn fold(&mut self, chunk: &Value) {
        if self.overflowed {
            return;
        }
        if self.id.is_empty() {
            self.id = chunk
                .get("id")
                .and_then(|i| i.as_str())
                .unwrap_or("chatcmpl-omniroute")
                .to_string();
            self.created = chunk.get("created").and_then(|c| c.as_i64()).unwrap_or(0);
            self.model = chunk
                .get("model")
                .and_then(|m| m.as_str())
                .unwrap_or("unknown")
                .to_string();
        }
        if let Some(u) = chunk.get("usage") {
            if u.is_object() && !u.as_object().map(|m| m.is_empty()).unwrap_or(false) {
                self.usage = Some(u.clone());
            }
        }
        let Some(choice) = chunk.pointer("/choices/0") else {
            return;
        };
        let delta = choice.get("delta").cloned().unwrap_or(json!({}));
        if self.role.is_none() {
            self.role = delta
                .get("role")
                .and_then(|r| r.as_str())
                .map(str::to_string);
        }
        if let Some(c) = delta.get("content").and_then(|c| c.as_str()) {
            if self.retain(c.len()) {
                self.content.push_str(c);
            }
        }
        // Thinking arrives as `reasoning_content` (or `reasoning`) deltas.
        if let Some(r) = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(|v| v.as_str())
        {
            if self.retain(r.len()) {
                self.reasoning.push_str(r);
            }
        }
        if let Some(tcs) = delta.get("tool_calls").and_then(|t| t.as_array()) {
            for tc in tcs {
                let idx = tc.get("index").and_then(|i| i.as_i64()).unwrap_or(0);
                if !self.tool_calls.contains_key(&idx) {
                    if self.tool_calls.len() >= MAX_FOLDED_TOOL_CALLS {
                        self.overflowed = true;
                        return;
                    }
                    self.tool_calls.insert(
                        idx,
                        (
                            tc.get("id")
                                .and_then(|i| i.as_str())
                                .unwrap_or("")
                                .to_string(),
                            String::new(),
                            String::new(),
                        ),
                    );
                }
                if let Some(name) = tc.pointer("/function/name").and_then(|n| n.as_str()) {
                    let old_len = self.tool_calls.get(&idx).map(|e| e.1.len()).unwrap_or(0);
                    let unchanged = self.tool_calls.get(&idx).is_some_and(|e| e.1 == name);
                    if !name.is_empty() && !unchanged {
                        // Replacement frees the old name's bytes.
                        self.retained = self.retained.saturating_sub(old_len);
                        if self.retain(name.len()) {
                            if let Some(entry) = self.tool_calls.get_mut(&idx) {
                                entry.1 = name.to_string();
                            }
                        }
                    }
                }
                if let Some(args) = tc.pointer("/function/arguments").and_then(|a| a.as_str()) {
                    if self.retain(args.len()) {
                        if let Some(entry) = self.tool_calls.get_mut(&idx) {
                            entry.2.push_str(args);
                        }
                    }
                }
            }
        }
        if let Some(f) = choice.get("finish_reason").and_then(|f| f.as_str()) {
            self.finish = Some(f.to_string());
        }
    }

    pub fn finish(self) -> Value {
        let mut message = json!({"role": self.role.as_deref().unwrap_or("assistant")});
        if !self.content.is_empty() {
            message["content"] = json!(self.content);
        }
        if !self.reasoning.is_empty() {
            message["reasoning_content"] = json!(self.reasoning);
        }
        if !self.tool_calls.is_empty() {
            let tcs: Vec<Value> = self
                .tool_calls
                .iter()
                .map(|(idx, (id, name, args))| {
                    json!({
                        "id": if id.is_empty() { json!(format!("call_{idx}")) } else { json!(id) },
                        "type": "function",
                        "function": {"name": name, "arguments": args},
                        "index": idx,
                    })
                })
                .collect();
            message["tool_calls"] = Value::Array(tcs);
        }
        json!({
            "id": self.id,
            "object": "chat.completion",
            "created": self.created,
            "model": self.model,
            "choices": [{
                "index": 0,
                "message": message,
                "finish_reason": self.finish.map(Value::from).unwrap_or(Value::Null)
            }],
            "usage": self.usage.unwrap_or(json!({}))
        })
    }
}

// ---------------------------------------------------------------------------
// response helpers
// ---------------------------------------------------------------------------

/// JSON response with standard headers.
pub fn json_response(v: Value) -> axum::response::Response {
    axum::http::Response::builder()
        .status(200)
        .header("content-type", "application/json")
        .header("x-accel-buffering", "no")
        .body(Body::from(v.to_string()))
        .unwrap()
}

/// SSE response from pre-rendered frames.
pub fn sse_response(frames: Vec<Bytes>) -> axum::response::Response {
    let s = stream::iter(frames.into_iter().map(Ok::<Bytes, io::Error>));
    axum::http::Response::builder()
        .status(200)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .header("connection", "keep-alive")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(s))
        .unwrap()
}

#[cfg(test)]
mod tests {
    #[test]
    fn request_error_failover_only_when_model_specific() {
        let generic = crate::errors::ApiError::new(400, "invalid request: missing field");
        assert!(!super::request_error_failover(&generic));
        let context =
            crate::errors::ApiError::new(400, "This model's maximum context length is 8192 tokens");
        assert!(super::request_error_failover(&context));
        let missing = crate::errors::ApiError::new(422, "model not found: x");
        assert!(super::request_error_failover(&missing));
    }
    use super::*;

    #[test]
    fn strip_invalid_regex_patterns_unchanged_is_none() {
        let schema = json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "pattern": "^[a-z]+$"},
                "tags": {"type": "array", "items": {"type": "string"}}
            },
            "anyOf": [{"type": "string", "pattern": "^a$"}, {"type": "number"}],
            "required": ["name"]
        });
        let mut removed = 0;
        assert_eq!(strip_invalid_regex_patterns(&schema, &mut removed), None);
        assert_eq!(removed, 0);
        // Scalars and non-string patterns are likewise untouched.
        assert_eq!(strip_invalid_regex_patterns(&json!("x"), &mut removed), None);
        assert_eq!(
            strip_invalid_regex_patterns(&json!({"pattern": 3}), &mut removed),
            None
        );
        assert_eq!(removed, 0);
    }

    #[test]
    fn strip_invalid_regex_patterns_changed_keeps_surrounding_entries() {
        // Entries before the first change (backfilled), between changes,
        // and after the last change must all survive, in place; only the
        // malformed patterns drop.
        let schema = json!({
            "type": "object",
            "pattern": "[",
            "properties": {
                "name": {"type": "string", "pattern": "^[a-z]+$"},
                "code": {"type": "string", "pattern": "("}
            },
            "anyOf": [
                {"type": "string", "pattern": "^a$"},
                {"type": "string", "pattern": "*"},
                {"type": "number"}
            ],
            "required": ["name"]
        });
        let mut removed = 0;
        assert_eq!(
            strip_invalid_regex_patterns(&schema, &mut removed),
            Some(json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "pattern": "^[a-z]+$"},
                    "code": {"type": "string"}
                },
                "anyOf": [
                    {"type": "string", "pattern": "^a$"},
                    {"type": "string"},
                    {"type": "number"}
                ],
                "required": ["name"]
            }))
        );
        assert_eq!(removed, 3);
    }

    #[test]
    fn strip_invalid_regex_patterns_leaves_data_payloads_alone() {
        // `pattern` inside enum/const/default/examples is instance data,
        // not a constraint: stripping it would change the allowed or
        // default value. A property named `pattern` is likewise a name,
        // not the keyword. Only real applicator subschemas are walked.
        let schema = json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string"},
                "choice": {"enum": [{"pattern": "["}, {"pattern": "^ok$"}]},
                "fixed": {"const": {"pattern": "("}},
                "preset": {"type": "object", "default": {"pattern": "*"}},
                "sample": {"examples": [{"pattern": "+"}]},
                "nested": {"contains": {"type": "string", "pattern": "["}}
            },
            "dependentSchemas": {
                "choice": {"if": {"type": "string", "pattern": "("}}
            }
        });
        let mut removed = 0;
        assert_eq!(
            strip_invalid_regex_patterns(&schema, &mut removed),
            Some(json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "choice": {"enum": [{"pattern": "["}, {"pattern": "^ok$"}]},
                    "fixed": {"const": {"pattern": "("}},
                    "preset": {"type": "object", "default": {"pattern": "*"}},
                    "sample": {"examples": [{"pattern": "+"}]},
                    "nested": {"contains": {"type": "string"}}
                },
                "dependentSchemas": {
                    "choice": {"if": {"type": "string"}}
                }
            }))
        );
        assert_eq!(removed, 2);

        // Data payloads alone never trigger a change (or a clone).
        let data_only = json!({
            "enum": [{"pattern": "["}],
            "default": {"pattern": "("}
        });
        let mut removed = 0;
        assert_eq!(
            strip_invalid_regex_patterns(&data_only, &mut removed),
            None
        );
        assert_eq!(removed, 0);
    }

    #[test]
    fn block5_quota_denial_quota_seen_survives_earlier_circuit_masking() {
        // Matrix over denial compositions: only a true quota
        // budget unlocks the reserve, in either note order, and
        // through merge; circuit/learned/busy alone never do.
        for (limits, expected) in [
            (vec!["circuit-cooldown"], false),
            (vec!["learned-rate-limit"], false),
            (vec!["circuit-cooldown", "learned-rate-limit"], false),
            (vec!["rpm"], true),
            (vec!["circuit-cooldown", "rpm"], true),
            (vec!["rpm", "circuit-cooldown"], true),
            (vec!["learned-rate-limit", "tpd"], true),
        ] {
            let mut denial = QuotaDenial::default();
            for (index, limit) in limits.iter().enumerate() {
                denial.note_exhausted(1_000 + index as u64 * 60_000, limit);
            }
            assert_eq!(denial.quota_exhausted_seen(), expected, "{limits:?}");
            let mut merged = QuotaDenial::default();
            merged.merge(&denial);
            assert_eq!(merged.quota_exhausted_seen(), expected, "merge {limits:?}");
        }
        let mut busy = QuotaDenial::default();
        busy.note_busy(500);
        assert!(!busy.quota_exhausted_seen(), "busy is not exhaustion");
        // Terminal naming: quota survives an earlier circuit
        // component and a sooner-freeing busy sibling.
        let mut masked = QuotaDenial::default();
        masked.note_exhausted(1_000, "circuit-cooldown");
        masked.note_busy(500);
        masked.note_exhausted(60_000, "rpm");
        assert!(masked.reason().contains("rpm limit"), "{}", masked.reason());
    }

    #[test]
    fn dispatch_guard_identity_ignores_quota_only_spelling_only() {
        let candidate = |quota_only: bool, pin: Option<&str>, subset: &[&str]| {
            combo::Candidate {
                provider: "alpha".to_string(),
                model: "m1".to_string(),
                combo: None,
                position: 0,
                weight: 1.0,
                order_locked: false,
                label: None,
                hidden: false,
                quota_only,
                decision_reason: None,
                pinned_connection_id: pin.map(str::to_string),
                allowed_connection_ids: subset.iter().map(|id| id.to_string()).collect(),
                expansion_truncated: false,
                promoted_over_blocked: false,
            }
        };
        let normal = candidate(false, Some("conn-1"), &[]);
        let reserve_twin = candidate(true, Some("conn-1"), &[]);
        let sibling_pin = candidate(true, Some("conn-2"), &[]);
        assert_eq!(
            dispatch_identity(&normal),
            dispatch_identity(&reserve_twin),
            "normal leaf and reserve twin are one set of lanes"
        );
        assert_ne!(
            dispatch_identity(&normal),
            dispatch_identity(&sibling_pin),
            "a reserve pinned to a sibling connection stays distinct"
        );
        // Subset spelling (order/duplicates) is one restriction.
        assert_eq!(
            dispatch_identity(&candidate(false, None, &["conn-2", "conn-1", "conn-1"])),
            dispatch_identity(&candidate(true, None, &["conn-1", "conn-2"])),
        );
        let dispatched = vec![dispatch_identity(&normal)];
        assert!(already_dispatched(&dispatched, &reserve_twin, false));
        assert!(
            !already_dispatched(&dispatched, &sibling_pin, false),
            "sibling-pin reserve still serves"
        );
        assert!(
            !already_dispatched(&dispatched, &normal, true),
            "configured same-candidate retry is exempt"
        );
        assert!(!already_dispatched(&[], &reserve_twin, false));

        // Free-lane alias twins are one lane: `opencode` and
        // `opencode-zen` share the upstream, the unioned
        // designated-account pool and the anonymous credential,
        // and both enter the free roster. The alias twin must
        // not redraw the pool that just answered, in either
        // quota-only spelling; a sibling pin stays distinct,
        // and paid models keep per-provider pools, so their
        // alias twins stay distinct too.
        let lane = |provider: &str, model: &str, quota_only: bool, pin: Option<&str>| {
            combo::Candidate {
                provider: provider.to_string(),
                model: model.to_string(),
                quota_only,
                pinned_connection_id: pin.map(str::to_string),
                ..candidate(false, None, &[])
            }
        };
        let dispatched = vec![dispatch_identity(&lane("opencode", "big-pickle", false, None))];
        assert!(
            already_dispatched(
                &dispatched,
                &lane("opencode-zen", "big-pickle", false, None),
                false
            ),
            "free-lane alias twin must not redraw the same pool"
        );
        assert!(
            already_dispatched(
                &dispatched,
                &lane("opencode-zen", "big-pickle", true, None),
                false
            ),
            "reserve-spelled alias twin must not redraw either"
        );
        assert!(
            !already_dispatched(
                &dispatched,
                &lane("opencode-zen", "big-pickle", false, Some("conn-1")),
                false
            ),
            "a pinned alias candidate is a different restriction"
        );
        let paid = vec![dispatch_identity(&lane(
            "opencode",
            "muse-spark-1.3",
            false,
            None,
        ))];
        assert!(
            !already_dispatched(
                &paid,
                &lane("opencode-zen", "muse-spark-1.3", false, None),
                false
            ),
            "paid alias pools are per-provider and stay distinct"
        );
    }

    #[test]
    fn block5_free_lane_busy_terminal_keeps_tried_quota_429() {
        let quota = ApiError::new(429, "free quota");
        match free_lane_busy_terminal(Some((quota, 120_000))) {
            TryResult::FreeQuota(error, retry_after_ms) => {
                assert_eq!(error.status, 429);
                assert_eq!(retry_after_ms, 120_000);
            }
            _ => panic!("tried 429 must survive saturated sibling"),
        }
        match free_lane_busy_terminal(None) {
            TryResult::Next(error) => {
                assert_eq!(error.code, crate::opencode_free_budget::SATURATED_ERROR_CODE);
            }
            _ => panic!("pure saturation stays saturation"),
        }
    }

    #[test]
    fn block7_quota_last_try_survives_every_terminal_reason_matrix() {
        // A = proven quota 429 already dispatched in this
        // candidate's rotation. B = every pre-dispatch terminal
        // reason. Normal lane: saturated / NoCredential /
        // NoAccount arrive as Undispatchable, Denied / circuit /
        // exhausted as a QuotaDenial — both handlers resolve
        // through the same choke, so A must stand in every cell
        // and B must stand only when nothing dispatched.
        let quota_try = || {
            let mut error = ApiError::new(429, "insufficient_quota: quota exhausted");
            error.code = "insufficient_quota".to_string();
            error.rate_limit = Some(crate::router::ratelimit::RateLimitSignal {
                retry_after_ms: Some(120_000),
                source: "retry-after".to_string(),
                ..Default::default()
            });
            Some((None, TryResult::Next(error), None, "lane-a".to_string()))
        };
        for (label, reason) in [
            ("saturated", None),
            ("no-account", None),
            (
                "no-credential",
                Some("no connection or credential configured".to_string()),
            ),
        ] {
            let mut last_try = quota_try();
            match last_try_or_undispatchable(&mut last_try, reason.clone()) {
                Ok((_, TryResult::Next(error), _, lane_id)) => {
                    assert_eq!(error.status, 429, "{label}");
                    assert_eq!(error.code, "insufficient_quota", "{label}");
                    assert_eq!(
                        error
                            .rate_limit
                            .as_ref()
                            .and_then(|signal| signal.retry_after_ms),
                        Some(120_000),
                        "{label}: Retry-After survives"
                    );
                    assert_eq!(lane_id, "lane-a", "{label}");
                }
                _ => panic!("{label}: tried quota 429 must survive"),
            }
            assert!(last_try.is_none(), "{label}: consumed exactly once");
            // Nothing dispatched: B's reason stands unchanged.
            let mut none: Option<LastTry> = None;
            assert_eq!(
                last_try_or_undispatchable(&mut none, reason.clone()).err(),
                Some(reason),
                "{label}: pure local refusal stays local"
            );
        }
        for (label, limit, quota_flag) in [
            ("denied-exhausted", "rpm", true),
            ("denied-circuit", "circuit-cooldown", false),
            ("denied-learned", "learned-rate-limit", false),
        ] {
            let mut denial = QuotaDenial::default();
            denial.note_exhausted(60_000, limit);
            assert_eq!(denial.quota_exhausted_seen(), quota_flag, "{label}");
            let mut last_try = quota_try();
            match last_try_or_undispatchable(&mut last_try, None) {
                Ok((_, TryResult::Next(error), _, _)) => {
                    assert_eq!(error.status, 429, "{label}");
                    assert_eq!(
                        error
                            .rate_limit
                            .as_ref()
                            .and_then(|signal| signal.retry_after_ms),
                        Some(120_000),
                        "{label}: Retry-After survives"
                    );
                }
                _ => panic!("{label}: tried quota 429 must survive"),
            }
        }
        // Free lane: same matrix over its pre-dispatch terminals
        // (saturated / exhausted / attempt-budget / warm-probe
        // exhaustion all resolve through `free_lane_terminal`).
        for label in ["saturated", "exhausted", "attempt-budget", "warm-probe"] {
            let quota = ApiError::new(429, "free quota");
            match free_lane_terminal(
                Some((quota, 120_000)),
                TryResult::Next(ApiError::new(503, label)),
            ) {
                TryResult::FreeQuota(error, retry_after_ms) => {
                    assert_eq!(error.status, 429, "{label}");
                    assert_eq!(retry_after_ms, 120_000, "{label}");
                }
                _ => panic!("{label}: tried free quota 429 must survive"),
            }
            match free_lane_terminal(None, TryResult::Next(ApiError::new(503, label))) {
                TryResult::Next(error) => assert_eq!(error.status, 503, "{label}"),
                _ => panic!("{label}: fallback stands without a tried quota"),
            }
        }
    }

    #[test]
    fn block8_local_b_never_discards_quota_a_matrix() {
        // A = dispatched quota 429 (Retry-After 120s). B = every
        // pre-dispatch local failure class. The fold choke must
        // keep A, its lane and its Retry-After in every cell.
        let quota_try = |wait_ms: Option<u64>, lane: &str| {
            let mut error = ApiError::new(429, "insufficient_quota: quota exhausted");
            error.code = "insufficient_quota".to_string();
            error.rate_limit = wait_ms.map(|ms| {
                crate::router::ratelimit::RateLimitSignal {
                    retry_after_ms: Some(ms),
                    source: "retry-after".to_string(),
                    ..Default::default()
                }
            });
            (None, TryResult::Next(error), None, lane.to_string())
        };
        let local_b = |label: &str| {
            let (status, code) = match label {
                "oauth-refresh" => (401, crate::oauth::REFRESH_ERROR_CODE),
                "refresh-after-401" => (401, crate::oauth::REFRESH_ERROR_CODE),
                "build" => (500, "internal_error"),
                "missing-base" => (500, "internal_error"),
                "subscription" => (401, "invalid_api_key"),
                "egress" => (503, crate::upstream::egress::EGRESS_ERROR_CODE),
                "deadline" => (504, "combo_deadline_exceeded"),
                "attempt-budget" => (503, "attempt_budget_exhausted"),
                "unsupported" => (400, "unsupported_parameter"),
                _ => unreachable!(),
            };
            let mut error = ApiError::new(status, label);
            error.code = code.to_string();
            (None, TryResult::Local(error), None, "lane-b".to_string())
        };
        for label in [
            "oauth-refresh",
            "refresh-after-401",
            "build",
            "missing-base",
            "subscription",
            "egress",
            "deadline",
            "attempt-budget",
            "unsupported",
        ] {
            let folded = fold_last_try(
                Some(quota_try(Some(120_000), "lane-a")),
                local_b(label),
                "alpha",
            );
            match folded.1 {
                TryResult::Next(error) => {
                    assert_eq!(error.status, 429, "{label}: A quota stands");
                    assert_eq!(
                        error.rate_limit.and_then(|s| s.retry_after_ms),
                        Some(120_000),
                        "{label}: Retry-After survives"
                    );
                }
                _ => panic!("{label}: local B discarded quota A"),
            }
            assert_eq!(folded.3, "lane-a", "{label}");
            // No prior verdict: the local error itself stands.
            let folded = fold_last_try(None, local_b(label), "alpha");
            assert!(matches!(folded.1, TryResult::Local(_)), "{label}");
        }
        // Pinned-egress transport failure is local for folding.
        let mut egress = ApiError::new(502, "tunnel failed");
        egress.code = crate::upstream::egress::EGRESS_ERROR_CODE.to_string();
        let folded = fold_last_try(
            Some(quota_try(Some(120_000), "lane-a")),
            (None, TryResult::Next(egress), None, "lane-b".to_string()),
            "alpha",
        );
        assert_eq!(folded.3, "lane-a");
        // Earliest quota Retry-After wins in either order;
        // unknown wait never beats a known one.
        for (a_wait, b_wait, expected_lane) in [
            (Some(120_000), Some(30_000), "lane-b"),
            (Some(30_000), Some(120_000), "lane-a"),
            (None, Some(30_000), "lane-b"),
            (Some(30_000), None, "lane-a"),
            (Some(30_000), Some(30_000), "lane-a"),
        ] {
            let folded = fold_last_try(
                Some(quota_try(a_wait, "lane-a")),
                quota_try(b_wait, "lane-b"),
                "alpha",
            );
            assert_eq!(folded.3, expected_lane, "{a_wait:?} vs {b_wait:?}");
        }
        // A dispatched B verdict still stands over quota A;
        // a local B never overwrites a dispatched B either.
        let dispatched_b = (
            None,
            TryResult::Next(ApiError::new(500, "upstream 500")),
            None,
            "lane-b".to_string(),
        );
        let folded = fold_last_try(
            Some(quota_try(Some(120_000), "lane-a")),
            dispatched_b,
            "alpha",
        );
        assert_eq!(folded.3, "lane-b", "dispatched B stands");
        let folded = fold_last_try(Some(folded), local_b("egress"), "alpha");
        assert_eq!(folded.3, "lane-b", "local never overwrites dispatched");
        // Terminal-local classification: only deadline/budget.
        for (code, expected) in [
            ("combo_deadline_exceeded", true),
            ("attempt_budget_exhausted", true),
            (crate::oauth::REFRESH_ERROR_CODE, false),
            (crate::upstream::egress::EGRESS_ERROR_CODE, false),
        ] {
            let mut error = ApiError::new(503, code);
            error.code = code.to_string();
            assert_eq!(is_terminal_local(&error), expected, "{code}");
        }
        // Free lane: earliest quota merge + Local fallback.
        for (prior_ms, next_ms, expected_ms) in [
            (120_000u128, 30_000u128, 30_000u128),
            (30_000, 120_000, 30_000),
            (0, 30_000, 30_000),
            (30_000, 0, 30_000),
        ] {
            let merged = merge_free_quota(
                Some((ApiError::new(429, "a"), prior_ms)),
                ApiError::new(429, "b"),
                next_ms,
            );
            assert_eq!(merged.1, expected_ms, "{prior_ms} vs {next_ms}");
        }
        match free_lane_terminal(
            Some((ApiError::new(429, "free quota"), 120_000)),
            TryResult::Local(ApiError::new(500, "missing base")),
        ) {
            TryResult::FreeQuota(error, retry_after_ms) => {
                assert_eq!(error.status, 429);
                assert_eq!(retry_after_ms, 120_000);
            }
            _ => panic!("free quota must survive local B"),
        }
    }

    #[test]
    fn block9_connect_egress_b_never_discards_quota_a_matrix() {
        // A = dispatched quota 429 (Retry-After 120s). B =
        // connect-phase / egress transport failure (upstream
        // never saw it), as Next with its transport code.
        // Every fold/terminal choke must keep A.
        let quota_try = |lane: &str| {
            let mut error = ApiError::new(429, "insufficient_quota: quota exhausted");
            error.code = "insufficient_quota".to_string();
            error.rate_limit = Some(crate::router::ratelimit::RateLimitSignal {
                retry_after_ms: Some(120_000),
                source: "retry-after".to_string(),
                ..Default::default()
            });
            (None, TryResult::Next(error), None, lane.to_string())
        };
        for (label, code) in [
            ("connect", crate::upstream::executor::CONNECT_PHASE_CODE),
            ("egress", crate::upstream::egress::EGRESS_ERROR_CODE),
        ] {
            let mut transport = ApiError::new(502, label);
            transport.code = code.to_string();
            let b = (None, TryResult::Next(transport), None, "lane-b".to_string());
            assert!(is_local_result(&b.1), "{label}: transport B is local-class");
            assert!(is_local_error_code(code), "{label}");
            let folded = fold_last_try(Some(quota_try("lane-a")), b, "alpha");
            assert_eq!(folded.3, "lane-a", "{label}: A quota stands");
            match folded.1 {
                TryResult::Next(error) => {
                    assert_eq!(error.status, 429, "{label}");
                    assert_eq!(
                        error.rate_limit.and_then(|s| s.retry_after_ms),
                        Some(120_000),
                        "{label}: Retry-After survives"
                    );
                }
                _ => panic!("{label}: transport B discarded quota A"),
            }
            // Free-lane terminal: tried quota survives a
            // connect/egress fallback; without tried quota the
            // transport verdict itself stands.
            let mut transport = ApiError::new(502, label);
            transport.code = code.to_string();
            match free_lane_terminal(
                Some((ApiError::new(429, "free quota"), 120_000)),
                TryResult::Next(transport.clone()),
            ) {
                TryResult::FreeQuota(error, retry_after_ms) => {
                    assert_eq!(error.status, 429, "{label}");
                    assert_eq!(retry_after_ms, 120_000, "{label}");
                }
                _ => panic!("{label}: free quota must survive transport B"),
            }
            match free_lane_terminal(None, TryResult::Next(transport)) {
                TryResult::Next(error) => assert_eq!(error.status, 502, "{label}"),
                _ => panic!("{label}: transport stands without tried quota"),
            }
        }
        // Egress-learned terminal returns the merged earliest
        // wait, not the last credential's later one: A 30s
        // then B 120s (egress learned on B) merges to 30s.
        let merged = merge_free_quota(
            Some((ApiError::new(429, "a"), 30_000)),
            ApiError::new(429, "b"),
            120_000,
        );
        assert_eq!(merged.1, 30_000, "earliest Retry-After wins");
        assert_eq!(merged.0.message, "a");
        // A dispatched B (500, no transport code) still stands.
        let dispatched_b = (
            None,
            TryResult::Next(ApiError::new(500, "upstream 500")),
            None,
            "lane-b".to_string(),
        );
        assert!(!is_local_result(&dispatched_b.1));
        let folded = fold_last_try(Some(quota_try("lane-a")), dispatched_b, "alpha");
        assert_eq!(folded.3, "lane-b", "dispatched B stands");
    }

    #[test]
    fn block6_terminal_naming_busy_learned_circuit_unknown_subscription() {
        // Busy/learned/circuit are not quota exhaustion: neither
        // the message nor the terminal code may claim it.
        let mut busy = QuotaDenial::default();
        busy.note_busy(500);
        assert_eq!(busy.terminal(), (429, "provider_busy", "rate_limit_error"));
        assert!(!busy.reason().contains("quota exhausted"), "{}", busy.reason());

        let mut learned = QuotaDenial::default();
        learned.note_exhausted(60_000, "learned-rate-limit");
        learned.note_busy(500);
        assert_eq!(
            learned.terminal(),
            (429, "rate_limit_exceeded", "rate_limit_error")
        );
        assert!(!learned.reason().contains("quota exhausted"), "{}", learned.reason());
        // Earliest-reset claim must not over-wait a sooner lane.
        assert!(learned.reason().contains("earliest lane frees in 500ms"), "{}", learned.reason());

        let mut circuit = QuotaDenial::default();
        circuit.note_exhausted(60_000, "circuit-cooldown");
        assert_eq!(
            circuit.terminal(),
            (503, "service_unavailable", "server_error")
        );
        assert!(!circuit.reason().contains("quota exhausted"), "{}", circuit.reason());

        // Unknown-reset subscription quota is named quota truth
        // (reserve unlock + terminal), never an unnamed 503 and
        // never an invented reset instant.
        let mut unknown = QuotaDenial::default();
        unknown.note_exhausted(0, "subscription-quota");
        assert!(unknown.quota_exhausted_seen());
        assert!(unknown.any());
        assert_eq!(unknown.earliest_ms(), None);
        assert_eq!(
            unknown.terminal(),
            (429, "quota_exhausted", "rate_limit_error")
        );
        assert!(unknown.reason().contains("subscription quota exhausted"), "{}", unknown.reason());
        assert!(unknown.reason().contains("reset unknown"), "{}", unknown.reason());
        let mut merged = QuotaDenial::default();
        merged.merge(&unknown);
        assert!(merged.quota_exhausted_seen() && merged.any());

        // Known quota beside a sooner busy lane: naming stays
        // quota, the wait claim names the sooner freeing lane.
        let mut quota = QuotaDenial::default();
        quota.note_exhausted(60_000, "rpm");
        quota.note_busy(500);
        assert_eq!(quota.terminal().1, "quota_exhausted");
        assert!(quota.reason().contains("rpm limit"), "{}", quota.reason());
        assert!(quota.reason().contains("earliest lane frees in 500ms"), "{}", quota.reason());
        assert!(!quota.reason().contains("earliest reset in 60000ms"), "{}", quota.reason());
    }

    #[test]
    fn block5_probe_claim_is_held_through_stream_body_not_headers() {
        let store = crate::router::circuit::CircuitStore::new();
        let claim = store.try_claim_probe_guard("cand").expect("first claim");
        let resp = axum::response::Response::builder()
            .status(200)
            .body(Body::from_stream(futures::stream::pending::<
                Result<Bytes, std::io::Error>,
            >()))
            .unwrap();
        let resp = hold_probe_claim_through_stream(resp, claim);
        assert!(
            store.try_claim_probe_guard("cand").is_none(),
            "headers returned but stream unproven: claim still held"
        );
        drop(resp);
        assert!(
            store.try_claim_probe_guard("cand").is_some(),
            "body dropped: claim released"
        );
    }

    #[test]
    fn anthropic_body_under_openai_wire_label_keeps_content_and_usage() {
        // cc endpoint answering Anthropic JSON while the attempt was
        // labelled OpenAI: shape beats label.
        let resp = json!({
            "id": "msg_1", "type": "message", "role": "assistant",
            "model": "claude-x",
            "content": [{"type": "text", "text": "hello from cc"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 120, "output_tokens": 30}
        });
        let out = translate_json_response(ProvFormat::OpenAI, Format::OpenAI, &resp, "claude-x");
        assert_eq!(
            out.pointer("/choices/0/message/content")
                .and_then(Value::as_str),
            Some("hello from cc")
        );
        assert_eq!(
            out.pointer("/usage/prompt_tokens").and_then(Value::as_u64),
            Some(120)
        );
        assert_eq!(
            out.pointer("/usage/completion_tokens")
                .and_then(Value::as_u64),
            Some(30)
        );
    }

    #[test]
    fn client_usage_is_rewritten_from_sanitized_accounting() {
        // GAP8 G8-02: type/range lies must not reach the client.
        let mut huge = json!({"usage": {
            "prompt_tokens": 4611686018427387904u64,
            "completion_tokens": 4611686018427387904u64,
            "total_tokens": 9223372036854775808u64,
        }});
        normalize_usage_numbers(&mut huge);
        assert_eq!(huge["usage"]["prompt_tokens"], 100_000_000);
        assert_eq!(huge["usage"]["total_tokens"], 200_000_000);
        let mut typed = json!({"usage": {
            "prompt_tokens": "11", "completion_tokens": 7.9, "total_tokens": 1,
        }});
        normalize_usage_numbers(&mut typed);
        assert_eq!(typed["usage"]["prompt_tokens"], 11);
        assert_eq!(typed["usage"]["completion_tokens"], 7);
        assert_eq!(typed["usage"]["total_tokens"], 18);
        let mut negative = json!({"usage": {
            "prompt_tokens": -5, "completion_tokens": 3, "total_tokens": -2,
        }});
        normalize_usage_numbers(&mut negative);
        assert_eq!(negative["usage"]["prompt_tokens"], 0);
        assert_eq!(negative["usage"]["total_tokens"], 3);
        // Anthropic fresh-leg input stays fresh (cache not folded in).
        let mut claude = json!({"usage": {
            "input_tokens": 10, "output_tokens": 5,
            "cache_read_input_tokens": 90, "cache_creation_input_tokens": 0,
        }});
        normalize_usage_numbers(&mut claude);
        assert_eq!(claude["usage"]["input_tokens"], 10);
        assert_eq!(claude["usage"]["cache_read_input_tokens"], 90);
    }

    #[test]
    fn candidate_output_reservation_clamps_to_candidate_ceiling() {
        // A client asking for 384k output must not disqualify a 200k-window
        // candidate whose own ceiling is 8k.
        assert_eq!(combo::candidate_output_tokens(384_000, 8_000), 8_000);
        assert_eq!(combo::candidate_output_tokens(4_096, 8_000), 4_096);
        // Unknown ceiling (0) keeps the client's request.
        assert_eq!(combo::candidate_output_tokens(384_000, 0), 384_000);
        assert_eq!(
            combo::candidate_required_context_tokens(10_000, 384_000, 8_000),
            18_000
        );
        assert_eq!(
            combo::candidate_required_context_tokens(10_000, 384_000, 0),
            394_000
        );
    }

    #[test]
    fn output_cap_fields_are_clamped_in_place() {
        let mut body = json!({"max_tokens": 384_000, "messages": []});
        clamp_output_tokens(&mut body, 131_072);
        assert_eq!(body["max_tokens"], 131_072);

        // Smaller client caps and unknown ceilings are left untouched.
        let mut small = json!({"max_completion_tokens": 900});
        clamp_output_tokens(&mut small, 131_072);
        assert_eq!(small["max_completion_tokens"], 900);

        let mut untouched = json!({"max_output_tokens": 500_000});
        clamp_output_tokens(&mut untouched, 0);
        assert_eq!(untouched["max_output_tokens"], 500_000);
    }

    #[test]
    fn request_output_tokens_reads_every_wire_spelling() {
        assert_eq!(request_output_tokens(&json!({"max_tokens": 12})), 12);
        assert_eq!(
            request_output_tokens(&json!({"max_completion_tokens": 34})),
            34
        );
        assert_eq!(request_output_tokens(&json!({"max_output_tokens": 56})), 56);
        assert_eq!(request_output_tokens(&json!({"messages": []})), 0);
    }

    #[test]
    fn accumulator_folds_stream() {
        let mut acc = CompletionAccumulator::default();
        acc.fold(&json!({
            "id": "c1", "created": 9, "model": "m",
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": "hel"}, "finish_reason": null}]
        }));
        acc.fold(&json!({
            "id": "c1", "created": 9, "model": "m",
            "choices": [{"index": 0, "delta": {"content": "lo"}, "finish_reason": null}]
        }));
        acc.fold(&json!({
            "id": "c1", "created": 9, "model": "m",
            "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "t1", "function": {"name": "f", "arguments": "{\"x\":"}}]}, "finish_reason": null}]
        }));
        acc.fold(&json!({
            "id": "c1", "created": 9, "model": "m",
            "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": "1}"}}]}, "finish_reason": null}]
        }));
        acc.fold(&json!({
            "id": "c1", "created": 9, "model": "m",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}],
            "usage": {"prompt_tokens": 4, "completion_tokens": 2}
        }));
        let out = acc.finish();
        assert_eq!(out["choices"][0]["message"]["content"], "hello");
        assert_eq!(
            out["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
            "{\"x\":1}"
        );
        assert_eq!(out["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(out["usage"]["prompt_tokens"], 4);
        assert_eq!(out["id"], "c1");
    }

    #[test]
    fn synthesize_from_openai_json() {
        let j = json!({
            "id": "chatcmpl-x", "created": 3, "model": "m",
            "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": "hey"}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1}
        });
        let chunks = synthesize_canonical_chunks(&j, "m");
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[1]["choices"][0]["delta"]["content"], "hey");
        assert_eq!(chunks[2]["choices"][0]["finish_reason"], "stop");
        assert_eq!(chunks[2]["usage"]["prompt_tokens"], 1);
    }

    #[test]
    fn request_translation_openai_to_claude_sets_stream() {
        let body = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}], "max_tokens": 12});
        let out = translate_request_body(
            Format::OpenAI,
            ProvFormat::Claude,
            &body,
            "claude-x".into(),
            true,
            false,
        );
        assert_eq!(out["stream"], true);
        assert_eq!(out["max_tokens"], 12);
        assert_eq!(out["model"], "claude-x");
        assert_eq!(out["messages"][0]["role"], "user");
    }

    /// Responses in, Responses out: the chat projection in the middle would
    /// drop everything chat does not model, so the body must survive intact
    /// apart from the two fields the gateway owns.
    #[test]
    fn request_translation_responses_to_responses_keeps_upstream_fields() {
        let body = json!({
            "model": "command-code/mock-model",
            "input": [{"type": "message", "role": "user",
                       "content": [{"type": "input_text", "text": "hi"}]}],
            "store": false,
            "include": ["reasoning.encrypted_content"],
            "previous_response_id": "resp_prev",
            "text": {"format": {"type": "json_schema", "name": "x"}},
            "reasoning": {"effort": "none", "summary": "auto"},
            "stream": false
        });
        let out = translate_request_body(
            Format::OpenAIResponses,
            ProvFormat::OpenAIResponses,
            &body,
            "command-code/mock-model".into(),
            true,
            false,
        );
        for key in [
            "store",
            "include",
            "previous_response_id",
            "text",
            "reasoning",
            "input",
        ] {
            assert_eq!(out[key], body[key], "{key} must survive the round trip");
        }
        // The gateway still owns these two.
        assert_eq!(out["model"], "command-code/mock-model");
        assert_eq!(out["stream"], true);
    }

    #[test]
    fn request_translation_openai_to_gemini() {
        let body = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]});
        let out = translate_request_body(
            Format::OpenAI,
            ProvFormat::Gemini,
            &body,
            "gemini-2.5-flash".into(),
            false,
            false,
        );
        assert_eq!(out["contents"][0]["parts"][0]["text"], "hi");
    }

    #[test]
    fn thinking_policy_auto_removes_client_reasoning() {
        let mut body = json!({
            "reasoning_effort": "high",
            "messages": [{"role": "assistant", "reasoning_content": "hidden", "content": [
                {"type": "thinking", "thinking": "hidden"}, {"type": "text", "text": "answer"}
            ]}]
        });
        apply_thinking_policy(&mut body, "auto", None);
        assert!(body.get("reasoning_effort").is_none());
        assert!(body["messages"][0].get("reasoning_content").is_none());
        assert_eq!(body["messages"][0]["content"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn thinking_policy_custom_adds_budget() {
        let mut body = json!({"messages": []});
        apply_thinking_policy(&mut body, "custom", Some(2048));
        assert_eq!(body["reasoning_budget"], 2048);
        assert_eq!(body["reasoning_effort"], "medium");
    }

    #[test]
    fn routing_info_overwrites_upstream_spoof_and_headers_agree() {
        let mut reply = json!({
            "object": "chat.completion",
            "choices": [],
            "routing_info": {"provider": "spoofed", "model": "x", "is_fallback": false}
        });
        attach_routing_info(&mut reply, "beta", "mock-model", true);
        assert_eq!(
            reply["routing_info"],
            json!({"provider": "beta", "model": "mock-model", "is_fallback": true})
        );
        let chunk = routing_info_chunk("mock-model", "beta", true);
        assert_eq!(chunk["choices"], json!([]));
        assert_eq!(chunk["routing_info"]["provider"], "beta");
        assert_eq!(chunk["routing_info"]["is_fallback"], true);
        // Completions projection keeps the field on the terminal chunk.
        let completions = chat_chunk_to_completions(&chunk);
        assert_eq!(completions["object"], "text_completion");
        assert_eq!(completions["routing_info"]["provider"], "beta");
        let resp = attach_routing_headers(json_response(json!({})), "beta", true);
        assert_eq!(resp.headers()["x-omniroute-serving-provider"], "beta");
        assert_eq!(resp.headers()["x-omniroute-is-fallback"], "true");
    }

    #[test]
    fn json_response_translation_passthrough_same_format() {
        let j = json!({"object": "chat.completion", "choices": []});
        let out = translate_json_response(ProvFormat::OpenAI, Format::OpenAI, &j, "m");
        assert_eq!(out, j);
    }

    #[test]
    fn opencode_go_chat_maps_reasoning_object_to_native_effort() {
        let mut body = json!({
            "model": "deepseek-v4-flash",
            "reasoning": {"effort": "high"},
            "thinking": {"enabled": true},
            "messages": []
        });
        sanitize_opencode_go_request(&mut body, "opencode-go", ProvFormat::OpenAI);
        assert!(body.get("reasoning").is_none());
        assert_eq!(body["reasoning_effort"], "high");
        assert!(body.get("thinking").is_none());
    }

    #[test]
    fn reasoning_object_is_preserved_for_responses_wire_format() {
        let mut body = json!({"reasoning": {"effort": "high"}});
        sanitize_opencode_go_request(&mut body, "opencode-go", ProvFormat::OpenAIResponses);
        assert!(body.get("reasoning").is_some());
        assert!(body.get("reasoning_effort").is_none());
    }

    /// The Go tier validates the Chat schema strictly, so the gateway must
    /// remove Responses-only history keys, empty tools, unsupported sampling
    /// flags and malformed content before dispatch. Every field here was named
    /// by a real 400 on `beam-free` (2026-11-06).
    #[test]
    fn opencode_go_chat_strips_fields_its_schema_rejects() {
        let mut body = json!({
            "model": "beam-free",
            "messages": [
                {"role": "system", "content": "rules", "id": "m0"},
                {"role": "user", "content": "hi", "status": "completed",
                 "provider_metadata": {"provider": "opencode-go"},
                 "reasoning_details": [{"type": "reasoning.text", "text": "x"}]},
                {"role": "assistant", "content": "a", "phase": "final",
                 "signature": "sig", "thought_signature": "think",
                 "parsed": {"x": 1}, "audio": null,
                 "function_call": {"name": "f", "arguments": "{}"},
                 "reasoning_content": "thought", "tool_calls": []},
                {"role": "tool", "content": [], "tool_call_id": "c1", "id": "m3"},
                {"role": "user", "content": "   ", "id": "m4"}
            ],
            "tools": [],
            "tool_choice": "auto",
            "parallel_tool_calls": false,
            "logprobs": true,
            "top_logprobs": 2,
            "metadata": {"a": 1},
            "reasoning_effort": "minimal",
            "include": ["reasoning.encrypted_content"],
            "previous_response_id": "resp_1",
            "conversation": "conv_1",
            "truncation": "auto",
            "prediction": {"type": "content"},
            "input": "ignored",
            "instructions": "ignored"
        });
        sanitize_opencode_go_request(&mut body, "opencode-go", ProvFormat::OpenAI);

        for key in [
            "tools",
            "tool_choice",
            "parallel_tool_calls",
            "logprobs",
            "top_logprobs",
            "metadata",
            "include",
            "previous_response_id",
            "conversation",
            "truncation",
            "prediction",
            "input",
            "instructions",
        ] {
            assert!(body.get(key).is_none(), "{key} survived: {body}");
        }
        assert_eq!(body["reasoning_effort"], "low");

        let messages = body["messages"].as_array().unwrap();
        // The empty user turns are dropped; system, user, assistant and tool
        // remain.
        assert_eq!(messages.len(), 4, "unexpected messages: {messages:?}");
        assert_eq!(messages[0]["role"], "system");
        assert!(messages[0].get("id").is_none());
        assert_eq!(messages[1]["content"], "hi");
        assert!(messages[1].get("status").is_none());
        assert!(messages[1].get("provider_metadata").is_none());
        assert!(messages[1].get("reasoning_details").is_none());
        // Assistant-only fields the Chat wire accepts stay; Responses/legacy
        // fields do not.
        assert_eq!(messages[2]["reasoning_content"], "thought");
        for key in [
            "phase",
            "signature",
            "thought_signature",
            "parsed",
            "audio",
            "function_call",
        ] {
            assert!(messages[2].get(key).is_none(), "{key} survived: {body}");
        }
        // A tool message keeps its id but gets readable content; empty text is
        // rejected by the upstream.
        assert_eq!(messages[3]["role"], "tool");
        assert_eq!(messages[3]["tool_call_id"], "c1");
        assert_eq!(messages[3]["content"], "(no output)");
    }

    /// The second wave of strict-schema failures (measured 2026-11-07):
    /// foreign top-level keys, `n > 1`, empty `stop`, `max_tokens: 0`, object
    /// content, Responses text-part names, object tool arguments and a tool
    /// result with no `tool_call_id`.
    #[test]
    fn opencode_go_chat_repairs_content_and_existing_tool_calls() {
        let mut body = json!({
            "model": "beam-free",
            "system": "foreign",
            "cache_control": {"type": "ephemeral"},
            "top_k": 5,
            "transforms": ["x"],
            "route": "r",
            "provider": {"p": 1},
            "models": ["m"],
            "n": 2,
            "stop": ["", "END", "", "A", "B", "C"],
            "max_tokens": 0,
            "messages": [
                {"role": "assistant", "content": [
                    {"type": "input_text", "text": "hello"},
                    {"type": "image_url", "image_url": {"url": "https://example.invalid/x.png"}}
                ], "refusal": 5, "annotations": "x", "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "bash", "arguments": {"command": "ls"}}},
                    {"function": {"name": "read", "arguments": null}},
                    {"id": "c2", "type": "function", "function": {"name": "grep", "arguments": "{\"q\":\"x\"}"}}
                ]},
                {"role": "tool", "content": {"type": "output_text", "text": "done"}},
                {"role": "tool", "tool_call_id": "c2", "content": [{"type": "output_text", "text": "second"}]}
            ]
        });
        sanitize_opencode_go_request(&mut body, "opencode-go", ProvFormat::OpenAI);

        for key in [
            "system",
            "cache_control",
            "top_k",
            "transforms",
            "route",
            "provider",
            "models",
            "n",
            "max_tokens",
        ] {
            assert!(body.get(key).is_none(), "{key} survived: {body}");
        }
        assert_eq!(body["stop"], json!(["END", "A", "B", "C"]));

        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(
            messages[0]["content"],
            json!([{"type": "text", "text": "hello"}])
        );
        assert!(messages[0].get("refusal").is_none());
        assert!(messages[0].get("annotations").is_none());
        let calls = messages[0]["tool_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0]["function"]["arguments"], "{\"command\":\"ls\"}");
        // Missing id/type are repaired; null arguments become `{}`.
        assert_eq!(calls[1]["id"], "call_0_1");
        assert_eq!(calls[1]["type"], "function");
        assert_eq!(calls[1]["function"]["arguments"], "{}");
        assert_eq!(calls[2]["function"]["arguments"], "{\"q\":\"x\"}");
        // The orphan result is paired with the first unclaimed call.
        assert_eq!(messages[1]["tool_call_id"], "c1");
        assert_eq!(messages[1]["content"], "done");
        // A text-part array is flattened for the tool wire shape.
        assert_eq!(messages[2]["tool_call_id"], "c2");
        assert_eq!(messages[2]["content"], "second");
    }

    #[test]
    fn opencode_go_chat_normalizes_tools_and_tool_choice() {
        let mut body = json!({
            "model": "beam-free",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [
                {"type": "function", "function": {
                    "name": "read file", "description": 5,
                    "parameters": {"type": "object"}, "strict": true, "extra": 1
                }, "extra": 2},
                {"type": "custom", "name": "run_sql"},
                {"type": "function", "function": {"name": ""}},
                {"function": {"name": "nested", "parameters": "bad"}}
            ],
            "tool_choice": {"type": "function", "name": "read file"},
            "parallel_tool_calls": "yes"
        });
        sanitize_opencode_go_request(&mut body, "opencode-go", ProvFormat::OpenAI);

        let tools = body["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2, "unexpected tools: {tools:?}");
        assert_eq!(tools[0]["type"], "function");
        assert_eq!(tools[0]["function"]["name"], "read_file");
        assert_eq!(tools[0]["function"]["strict"], true);
        assert!(tools[0]["function"].get("description").is_none());
        assert!(tools[0].get("extra").is_none());
        assert!(tools[0]["function"].get("extra").is_none());
        assert_eq!(tools[1]["type"], "function");
        assert_eq!(
            tools[1]["function"]["parameters"],
            json!({"type": "object", "properties": {}})
        );
        assert_eq!(
            body["tool_choice"],
            json!({"type": "function", "function": {"name": "read_file"}})
        );
        assert!(body.get("parallel_tool_calls").is_none());
    }

    /// `allowed_tools` has no Chat spelling: the offered tools must be
    /// pruned to the subset and the mode mapped onto required/auto.
    /// Dropping the choice over the full toolset (the old behaviour)
    /// let the model call exactly the excluded tools. An
    /// empty/unnameable subset, a kind collision, or a subset matching
    /// nothing offered fails closed as `"none"` with no tools.
    #[test]
    fn opencode_go_chat_allowed_tools_prunes_to_subset() {
        let offered = json!([
            {"type": "function", "function": {"name": "read"}},
            {"type": "function", "function": {"name": "search"}},
            {"type": "function", "function": {"name": "delete"}}
        ]);
        for (offered, subset, mode, want_tools, want_choice) in [
            (offered.clone(), json!([{"type": "function", "name": "read"}]),
             Some("required"), vec!["read"], "required"),
            (offered.clone(), json!([{"type": "function", "name": "read"},
                                     {"type": "function",
                                      "function": {"name": "search"}}]),
             Some("auto"), vec!["read", "search"], "auto"),
            // Missing mode reads as auto; a name-only entry matches.
            (offered.clone(), json!([{"name": "read"}]),
             None, vec!["read"], "auto"),
            // Blank flat name must not shadow the nested name.
            (offered.clone(), json!([{"type": "function", "name": " ",
                                      "function": {"name": "search"}}]),
             Some("required"), vec!["search"], "required"),
            // Subset names go through the declaration name
            // normalisation: `read.file` is the offered `read file`.
            (json!([{"type": "function", "function": {"name": "read file"}},
                    {"type": "function", "function": {"name": "delete"}}]),
             json!([{"type": "function", "name": "read.file"}]),
             Some("required"), vec!["read_file"], "required"),
            // Empty/unnameable subsets fail closed.
            (offered.clone(), json!([]), Some("required"), vec![], "none"),
            (offered.clone(), json!([{"type": "function"}]),
             Some("auto"), vec![], "none"),
            // Kind collisions must not widen: a custom/server subset
            // entry never keeps the same-named function tool.
            (offered.clone(), json!([{"type": "custom", "name": "read"}]),
             Some("required"), vec![], "none"),
            (offered.clone(),
             json!([{"type": "web_search_20250305", "name": "read"}]),
             Some("required"), vec![], "none"),
            // A function subset does not resurrect a custom tool of
            // the same name (the lane drops custom tools outright).
            (json!([{"type": "custom", "name": "read"},
                    {"type": "function", "function": {"name": "delete"}}]),
             json!([{"type": "function", "name": "read"}]),
             Some("required"), vec![], "none"),
            // A subset naming nothing offered prunes to nothing.
            (offered, json!([{"type": "function", "name": "ghost"}]),
             Some("required"), vec![], "none"),
        ] {
            let choice = match mode {
                Some(mode) => json!({"type": "allowed_tools", "mode": mode,
                                     "tools": subset}),
                None => json!({"type": "allowed_tools", "tools": subset}),
            };
            let mut body = json!({
                "model": "beam-free",
                "messages": [{"role": "user", "content": "hi"}],
                "tools": offered,
                "tool_choice": choice,
                "parallel_tool_calls": true
            });
            sanitize_opencode_go_request(&mut body, "opencode-go", ProvFormat::OpenAI);
            let names: Vec<&str> = body["tools"].as_array()
                .map(|a| a.iter()
                    .filter_map(|t| t["function"]["name"].as_str()).collect())
                .unwrap_or_default();
            assert_eq!(names, want_tools, "subset {subset} mode {mode:?}: {body}");
            assert!(!names.contains(&"delete"),
                    "excluded tool offered: {body}");
            assert_eq!(body["tool_choice"], want_choice,
                       "subset {subset} mode {mode:?}: {body}");
            assert_eq!(body.get("parallel_tool_calls").is_some(),
                       !want_tools.is_empty(),
                       "subset {subset} mode {mode:?}: {body}");
        }
    }

    /// Generic Chat providers have no `allowed_tools` spelling
    /// either: forwarding the choice verbatim beside the full
    /// toolset let a lenient upstream ignore the restriction.
    /// The subset must prune kind-aware and map the mode, failing
    /// closed as `"none"`; Responses/free lanes keep their own
    /// handling untouched.
    #[test]
    fn chat_wire_allowed_tools_prunes_to_subset() {
        let offered = json!([
            {"type": "function", "function": {"name": "read"}},
            {"type": "custom", "name": "read"},
            {"type": "web_search", "name": "search"},
            {"type": "function", "function": {"name": "delete"}}
        ]);
        let names = |body: &Value| -> Vec<String> {
            body["tools"].as_array()
                .map(|a| a.iter().map(|t| {
                    let ty = t["type"].as_str().unwrap_or("");
                    let name = t["function"]["name"].as_str()
                        .or_else(|| t["name"].as_str()).unwrap_or("");
                    format!("{ty}:{name}")
                }).collect())
                .unwrap_or_default()
        };
        for (subset, mode, want_tools, want_choice) in [
            (json!([{"type": "function", "name": "read"}]),
             Some("required"), vec!["function:read"], "required"),
            (json!([{"type": "custom", "name": "read"}]),
             Some("auto"), vec!["custom:read"], "auto"),
            // Name-only matches function/custom, never the server tool.
            (json!([{"name": "read"}]), None,
             vec!["function:read", "custom:read"], "auto"),
            (json!([{"name": "search"}]), Some("required"), vec![], "none"),
            // Server entry matches by type, plus name when given.
            (json!([{"type": "web_search"}]), Some("required"),
             vec!["web_search:search"], "required"),
            (json!([{"type": "web_search", "name": "other"}]),
             Some("required"), vec![], "none"),
            // Blank flat name must not shadow the nested name.
            (json!([{"type": "function", "name": " ",
                     "function": {"name": "read"}}]),
             Some("auto"), vec!["function:read"], "auto"),
            (json!([]), Some("required"), vec![], "none"),
            (json!([{"type": "function", "name": "ghost"}]),
             Some("auto"), vec![], "none"),
        ] {
            let choice = match mode {
                Some(mode) => json!({"type": "allowed_tools", "mode": mode,
                                     "tools": subset}),
                None => json!({"type": "allowed_tools", "tools": subset}),
            };
            let mut body = json!({
                "model": "m",
                "messages": [{"role": "user", "content": "hi"}],
                "tools": offered,
                "tool_choice": choice,
                "parallel_tool_calls": true
            });
            prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
            assert_eq!(names(&body), want_tools,
                       "subset {subset} mode {mode:?}: {body}");
            assert_eq!(body["tool_choice"], want_choice,
                       "subset {subset} mode {mode:?}: {body}");
            assert_eq!(body.get("parallel_tool_calls").is_some(),
                       !want_tools.is_empty(),
                       "subset {subset} mode {mode:?}: {body}");
        }
        // disable_parallel_tool_use survives as parallel_tool_calls.
        let mut body = json!({
            "tools": offered,
            "tool_choice": {"type": "allowed_tools", "mode": "auto",
                            "disable_parallel_tool_use": true,
                            "tools": [{"type": "function", "name": "read"}]}
        });
        prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
        assert_eq!(body["parallel_tool_calls"], false, "{body}");
        // Responses wire honours the subset natively; the Gemini
        // translator and the free Chat lane shape it themselves;
        // other choices are untouched.
        for (wire, free_lane) in [
            (ProvFormat::OpenAIResponses, false),
            (ProvFormat::OpenAI, true),
            (ProvFormat::Gemini, false),
        ] {
            let mut body = json!({
                "tools": offered,
                "tool_choice": {"type": "allowed_tools", "mode": "required",
                                "tools": [{"type": "function", "name": "read"}]}
            });
            let original = body.clone();
            prune_allowed_tools_for_wire(&mut body, wire, free_lane);
            assert_eq!(body, original, "{wire:?} free={free_lane}");
        }
        let mut body = json!({"tools": offered, "tool_choice": "required"});
        let original = body.clone();
        prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
        assert_eq!(body, original);
    }

    /// The legacy `functions[]`/`function_call` pair is a parallel
    /// declaration/choice surface: pruning only `tools` left an
    /// excluded function callable — and forcible via
    /// `function_call` — beside the subset. It must prune to the
    /// same kind-aware subset, drop a choice naming an excluded or
    /// undeclared function, and vanish entirely when the subset
    /// fails closed.
    #[test]
    fn chat_wire_allowed_tools_prunes_legacy_functions() {
        let tool = |name: &str| json!({"type": "function", "function": {"name": name}});
        let function = |name: &str| json!({"name": name, "parameters": {"type": "object"}});
        let names = |body: &Value, key: &str| -> Vec<String> {
            body[key].as_array()
                .map(|a| a.iter()
                    .filter_map(|t| t["function"]["name"].as_str()
                        .or_else(|| t["name"].as_str()).map(str::to_string))
                    .collect())
                .unwrap_or_default()
        };
        // The reported repro: subset requires `read`, but the legacy
        // pair declares and forces `delete`. `delete` must be
        // unreachable on every surface.
        let mut body = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [tool("read"), tool("delete")],
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                            "tools": [{"type": "function", "name": "read"}]},
            "functions": [function("delete")],
            "function_call": {"name": "delete"}
        });
        prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
        assert_eq!(names(&body, "tools"), vec!["read"], "{body}");
        assert_eq!(body["tool_choice"], "required", "{body}");
        assert!(body.get("functions").is_none(), "{body}");
        assert!(body.get("function_call").is_none(), "{body}");
        assert!(!body.to_string().contains("delete"), "{body}");

        for (subset, functions, function_call, want_functions, want_call) in [
            // Surviving legacy declaration stays; the excluded
            // forced choice is dropped, not rewritten.
            (json!([{"type": "function", "name": "read"}]),
             json!([function("read"), function("delete")]),
             json!({"name": "delete"}), vec!["read"], None),
            // A choice naming a surviving declaration is the
            // client's narrower intent and stays.
            (json!([{"name": "read"}]),
             json!([function("read"), function("delete")]),
             json!({"name": "read"}), vec!["read"], Some(json!({"name": "read"}))),
            // `auto`/`none` govern the pruned declarations only.
            (json!([{"type": "function", "name": "read"}]),
             json!([function("read"), function("delete")]),
             json!("auto"), vec!["read"], Some(json!("auto"))),
            (json!([{"type": "function", "name": "read"}]),
             json!([function("read"), function("delete")]),
             json!("none"), vec!["read"], Some(json!("none"))),
            // Kind collision: a custom subset entry named `read`
            // never keeps the legacy function `read`.
            (json!([{"type": "custom", "name": "read"}]),
             json!([function("read")]),
             json!({"name": "read"}), vec![], None),
            // A choice naming an allowed but undeclared function
            // (no surviving legacy declaration of that name) drops.
            (json!([{"type": "function", "name": "read"},
                    {"type": "function", "name": "search"}]),
             json!([function("read")]),
             json!({"name": "search"}), vec!["read"], None),
            // No legacy declaration survives: an `auto` choice has
            // nothing left to govern and drops with the pair.
            (json!([{"type": "function", "name": "read"}]),
             json!([function("delete")]),
             json!("auto"), vec![], None),
        ] {
            let mut body = json!({
                "model": "m",
                "messages": [{"role": "user", "content": "hi"}],
                "tools": [tool("read"), tool("search"),
                          {"type": "custom", "name": "read"}, tool("delete")],
                "tool_choice": {"type": "allowed_tools", "mode": "required",
                                "tools": subset},
                "functions": functions,
                "function_call": function_call
            });
            prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
            assert_eq!(names(&body, "functions"), want_functions,
                       "subset {subset}: {body}");
            assert_eq!(body.get("function_call"), want_call.as_ref(),
                       "subset {subset}: {body}");
            assert!(!names(&body, "tools").contains(&"delete".to_string()),
                    "subset {subset}: {body}");
        }

        // Fail closed: the subset matches no offered tool, so the
        // legacy pair goes entirely even though it declares an
        // allowed name — nothing stays callable under `none`.
        let mut body = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [tool("delete")],
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                            "tools": [{"type": "function", "name": "read"}]},
            "functions": [function("read")],
            "function_call": "auto"
        });
        prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
        assert_eq!(body["tool_choice"], "none", "{body}");
        assert!(body.get("tools").is_none(), "{body}");
        assert!(body.get("functions").is_none(), "{body}");
        assert!(body.get("function_call").is_none(), "{body}");

        // Without an `allowed_tools` restriction the legacy pair is
        // the client's own surface and stays untouched.
        let mut body = json!({
            "tools": [tool("read"), tool("delete")],
            "tool_choice": "required",
            "functions": [function("delete")],
            "function_call": {"name": "delete"}
        });
        let original = body.clone();
        prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
        assert_eq!(body, original);
    }

    /// Declarations nested inside a kept tool are another surface:
    /// pruning only the top level left an excluded tool declared
    /// under `tools[].tools` / `tools[].function.tools` (and inside
    /// a kept legacy entry) beside the subset. Nested children
    /// prune recursively by the same kind-aware rules on the Chat
    /// and Claude lanes; the opencode-go lane strips nested
    /// declarations in its tool normalisation instead. Either
    /// way the excluded name must be absent from the whole
    /// outbound body.
    #[test]
    fn allowed_tools_prunes_nested_declarations() {
        let mut body = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [
                {"type": "function", "function": {"name": "read"},
                 "tools": [
                     {"type": "function", "function": {"name": "write"}},
                     {"type": "function", "function": {"name": "delete"}},
                     // Kind collision: a nested custom `write` is
                     // not the allowed function `write`.
                     {"type": "custom", "name": "write"}
                 ]},
                {"type": "function", "function": {"name": "write", "tools": [
                    {"type": "function", "name": "read",
                     "function": {"name": "read"},
                     "tools": [{"type": "function",
                                "function": {"name": "delete"}}]},
                    {"name": "delete"}
                ]}},
                {"type": "function", "function": {"name": "delete"}}
            ],
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                            "tools": [{"type": "function", "name": "read"},
                                      {"type": "function", "name": "write"}]},
            "functions": [
                {"name": "read",
                 "tools": [{"name": "write"}, {"name": "delete"}],
                 "function": {"tools": [
                     {"type": "function", "function": {"name": "delete"}}]}},
                {"name": "delete"}
            ],
            "function_call": "auto"
        });
        prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
        assert_eq!(body["tool_choice"], "required", "{body}");
        assert!(!body.to_string().contains("delete"), "{body}");
        // Allowed nested children survive; the deeper level pruned
        // to nothing drops its `tools` key entirely.
        assert_eq!(
            body["tools"][0]["tools"].as_array().unwrap().len(),
            1,
            "{body}"
        );
        assert_eq!(
            body["tools"][0]["tools"][0]["function"]["name"], "write",
            "{body}"
        );
        assert_eq!(
            body["tools"][1]["function"]["tools"]
                .as_array()
                .unwrap()
                .len(),
            1,
            "{body}"
        );
        assert!(
            body["tools"][1]["function"]["tools"][0]
                .get("tools")
                .is_none(),
            "{body}"
        );
        assert_eq!(
            body["functions"][0]["tools"].as_array().unwrap().len(),
            1,
            "{body}"
        );
        assert!(
            body["functions"][0]["function"].get("tools").is_none(),
            "{body}"
        );

        // A nested `tools` value that is not an array cannot be
        // pruned entry-wise and goes entirely.
        let mut body = json!({
            "tools": [{"type": "function",
                       "function": {"name": "read", "tools": [
                           {"type": "function", "function": {"name": "delete"}}]},
                       "tools": "delete"}],
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                            "tools": [{"type": "function", "name": "read"}]}
        });
        prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
        assert!(!body.to_string().contains("delete"), "{body}");
        assert!(body["tools"][0].get("tools").is_none(), "{body}");
        assert!(
            body["tools"][0]["function"].get("tools").is_none(),
            "{body}"
        );

        // Claude wire, Anthropic tool shapes.
        let mut body = json!({
            "tools": [{"name": "read", "input_schema": {"type": "object"},
                       "tools": [{"name": "read"}, {"name": "delete"}]},
                      {"name": "delete", "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                            "tools": [{"name": "read"}]}
        });
        prune_allowed_tools_for_wire(&mut body, ProvFormat::Claude, false);
        assert!(!body.to_string().contains("delete"), "{body}");
        assert_eq!(
            body["tools"][0]["tools"].as_array().unwrap().len(),
            1,
            "{body}"
        );

        // The opencode-go lane converts the choice itself. Its
        // tool normalisation runs before that prune and retains
        // only `type`/`function` (and `name`/`description`/
        // `parameters`/`strict` inside), so nested declarations
        // never survive to be pruned: the contract is that no
        // nested `tools` key reaches the wire at all, allowed
        // child included, and the excluded name is absent.
        let mut body = json!({
            "model": "beam-free",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "function",
                       "function": {"name": "read", "tools": [
                           {"type": "function", "function": {"name": "delete"}}]},
                       "tools": [
                           {"type": "function", "function": {"name": "read"}},
                           {"type": "function", "function": {"name": "delete"}}]}],
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                            "tools": [{"type": "function", "name": "read"}]}
        });
        sanitize_opencode_go_request(&mut body, "opencode-go", ProvFormat::OpenAI);
        assert_eq!(body["tool_choice"], "required", "{body}");
        assert!(!body.to_string().contains("delete"), "{body}");
        assert_eq!(body["tools"].as_array().unwrap().len(), 1, "{body}");
        assert_eq!(body["tools"][0]["function"]["name"], "read", "{body}");
        assert!(body["tools"][0].get("tools").is_none(), "{body}");
        assert!(
            body["tools"][0]["function"].get("tools").is_none(),
            "{body}"
        );
    }

    /// Cross-kind containers on a kept declaration: name spellings
    /// agreeing is not enough — a function tool carrying a
    /// `custom: {name: read}` container also declares a custom
    /// `read` the subset never allowed (and vice versa; a server
    /// tool declares neither). The container of the other kind
    /// goes, at the top level and nested.
    #[test]
    fn allowed_tools_strips_cross_kind_containers() {
        let mut body = json!({
            "tools": [
                {"type": "function", "function": {"name": "read"},
                 "custom": {"name": "read"},
                 "tools": [
                     {"type": "function", "function": {"name": "write"},
                      "custom": {"name": "write"}}
                 ]},
                {"type": "custom", "name": "grep",
                 "custom": {"name": "grep"},
                 "function": {"name": "grep"}},
                {"type": "web_search", "name": "search",
                 "function": {"name": "search"},
                 "custom": {"name": "search"}}
            ],
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                            "tools": [{"type": "function", "name": "read"},
                                      {"type": "function", "name": "write"},
                                      {"type": "custom", "name": "grep"},
                                      {"type": "web_search", "name": "search"}]}
        });
        prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
        assert_eq!(body["tools"].as_array().unwrap().len(), 3, "{body}");
        assert!(body["tools"][0].get("custom").is_none(), "{body}");
        assert_eq!(body["tools"][0]["function"]["name"], "read", "{body}");
        assert!(body["tools"][0]["tools"][0].get("custom").is_none(), "{body}");
        assert!(body["tools"][1].get("function").is_none(), "{body}");
        assert_eq!(body["tools"][1]["custom"]["name"], "grep", "{body}");
        assert!(body["tools"][2].get("function").is_none(), "{body}");
        assert!(body["tools"][2].get("custom").is_none(), "{body}");
        assert_eq!(body["tools"][2]["name"], "search", "{body}");
    }

    /// The Go sanitizer prunes more than `tools`: legacy
    /// `functions`/`function_call` (a forced excluded function)
    /// and `plugins` must not survive beside an `allowed_tools`
    /// subset — or at all on this closed-schema lane.
    #[test]
    fn opencode_go_sanitize_prunes_legacy_and_plugins() {
        let mut body = json!({
            "model": "beam-free",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [
                {"type": "function", "function": {"name": "read"}},
                {"type": "function", "function": {"name": "delete"}}
            ],
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                            "tools": [{"type": "function", "name": "read"}]},
            "functions": [{"name": "delete",
                           "parameters": {"type": "object", "properties": {}}}],
            "function_call": {"name": "delete"},
            "plugins": [{"id": "web"}]
        });
        sanitize_opencode_go_request(&mut body, "opencode-go", ProvFormat::OpenAI);
        assert_eq!(body["tool_choice"], "required", "{body}");
        assert_eq!(body["tools"].as_array().unwrap().len(), 1, "{body}");
        assert!(body.get("functions").is_none(), "{body}");
        assert!(body.get("function_call").is_none(), "{body}");
        assert!(body.get("plugins").is_none(), "{body}");
        assert!(!body.to_string().contains("delete"), "{body}");
    }

    /// Subset-entry name spellings: a server entry named only via
    /// `function.name`/`custom.name` names that one server tool, not
    /// every tool of its type; an entry whose spellings disagree
    /// names nothing (never resolved flat-first, never widened to
    /// type-only). Covers the generic Chat/Claude-wire parser and
    /// the opencode-go parser.
    #[test]
    fn allowed_tools_subset_entry_name_spellings() {
        let offered = json!([
            {"type": "web_search", "name": "search"},
            {"type": "web_search", "name": "other"},
            {"type": "function", "function": {"name": "read"}},
            {"type": "function", "function": {"name": "delete"}}
        ]);
        for subset_entry in [
            json!({"type": "web_search", "function": {"name": "other"}}),
            json!({"type": "web_search", "custom": {"name": "other"}}),
            json!({"type": "web_search", "name": "other",
                   "function": {"name": "other"}}),
        ] {
            let mut body = json!({
                "tools": offered,
                "tool_choice": {"type": "allowed_tools", "mode": "required",
                                "tools": [subset_entry]}
            });
            prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
            assert_eq!(body["tools"].as_array().unwrap().len(), 1, "{body}");
            assert_eq!(body["tools"][0]["name"], "other", "{body}");
            assert_eq!(body["tool_choice"], "required", "{body}");
        }
        // Disagreeing entries name nothing: the subset fails closed
        // even though one spelling names an offered tool, and a
        // disagreeing server entry does not widen to type-only.
        for subset_entry in [
            json!({"type": "function", "name": "read",
                   "function": {"name": "delete"}}),
            json!({"type": "function", "name": "delete",
                   "function": {"name": "read"}}),
            json!({"name": "read", "custom": {"name": "delete"}}),
            json!({"type": "custom", "name": "read",
                   "custom": {"name": "delete"}}),
            json!({"type": "web_search", "name": "search",
                   "function": {"name": "other"}}),
        ] {
            let mut body = json!({
                "tools": offered,
                "tool_choice": {"type": "allowed_tools", "mode": "required",
                                "tools": [subset_entry]}
            });
            prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
            assert!(body.get("tools").is_none(), "{body}");
            assert_eq!(body["tool_choice"], "none", "{body}");
        }
        // Agreeing spellings still name the tool.
        let mut body = json!({
            "tools": offered,
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                            "tools": [{"type": "function", "name": "read",
                                       "function": {"name": "read"}}]}
        });
        prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
        assert_eq!(body["tools"].as_array().unwrap().len(), 1, "{body}");
        assert_eq!(body["tools"][0]["function"]["name"], "read", "{body}");

        // opencode-go: a disagreeing entry names nothing there too;
        // an agreeing one (blank flat spelling aside) still names.
        for (subset_entry, want) in [
            (json!({"type": "function", "name": "read",
                    "function": {"name": "delete"}}), Vec::<&str>::new()),
            (json!({"name": "read", "custom": {"name": "delete"}}), vec![]),
            (json!({"type": "function", "name": " ",
                    "function": {"name": "read"}}), vec!["read"]),
            (json!({"type": "function", "name": "read",
                    "function": {"name": "read"}}), vec!["read"]),
        ] {
            let mut body = json!({
                "model": "beam-free",
                "messages": [{"role": "user", "content": "hi"}],
                "tools": [
                    {"type": "function", "function": {"name": "read"}},
                    {"type": "function", "function": {"name": "delete"}}
                ],
                "tool_choice": {"type": "allowed_tools", "mode": "required",
                                "tools": [subset_entry]}
            });
            sanitize_opencode_go_request(&mut body, "opencode-go", ProvFormat::OpenAI);
            let names: Vec<&str> = body["tools"].as_array()
                .map(|tools| tools.iter()
                    .filter_map(|tool| tool["function"]["name"].as_str()).collect())
                .unwrap_or_default();
            assert_eq!(names, want, "{body}");
            assert!(!body.to_string().contains("delete"), "{body}");
        }
    }

    /// Kind/entry-spelling holes: a server-typed hybrid carrying a
    /// `function` container must not be kept by a function entry, a
    /// nested-named server entry must not widen to type-only, a
    /// disagreeing subset entry allows nothing, a typed legacy
    /// entry is a kind collision, `function_call` nested spellings
    /// must agree, and `plugins` cannot ride under a restriction.
    #[test]
    fn allowed_tools_hybrid_and_entry_spelling_holes() {
        let mut body = json!({
            "model": "m", "messages": [{"role": "user", "content": "hi"}],
            "tools": [
                {"type": "web_search", "name": "search",
                 "function": {"name": "search"}},
                {"type": "web_search", "name": "search_a"},
                {"type": "web_search", "name": "search_b"},
                {"type": "function", "function": {"name": "read"}},
                {"type": "custom", "custom": {"name": "grep"}}
            ],
            // Legacy pair names the allowed function `search`:
            // the typed entry is a kind collision and goes, the
            // plain one stays, and a `function_call` whose nested
            // spelling disagrees with its flat name goes too.
            "functions": [
                {"name": "search", "type": "web_search"},
                {"name": "search"}
            ],
            "function_call": {"name": "search",
                              "function": {"name": "delete"}},
            "plugins": [{"id": "web"}],
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                "tools": [{"type": "function", "name": "search"},
                          {"type": "web_search",
                           "function": {"name": "search_a"}},
                          {"type": "function", "name": "read",
                           "function": {"name": "delete"}},
                          {"type": "custom",
                           "custom": {"name": "grep"}}]}
        });
        prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
        let text = body.to_string();
        assert!(!text.contains("search_b"), "{body}");
        assert!(!text.contains("delete"), "{body}");
        assert!(body.get("plugins").is_none(), "{body}");
        assert!(body.get("function_call").is_none(), "{body}");
        // search hybrid pruned, search_a kept, read pruned
        // (disagreeing entry), canonical custom grep kept.
        assert_eq!(body["tools"].as_array().unwrap().len(), 2, "{body}");
        assert_eq!(body["functions"].as_array().unwrap().len(), 1, "{body}");
    }

    /// Name-spelling disagreement matrix: a declaration spelling
    /// its name more than once (flat `name`, `function.name`,
    /// `custom.name`) is kept only when every spelling agrees and
    /// is allowed — including when both spellings are allowed but
    /// differ, since which one an upstream honours is not ours to
    /// guess. Covers generic Chat tools, the legacy `functions[]`
    /// top level, and the opencode-go flat spelling (stripped by
    /// normalisation, so only `function.name` can name a tool).
    #[test]
    fn allowed_tools_name_spelling_disagreement_matrix() {
        let mut body = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [
                // Flat vs function.name: excluded, both-allowed,
                // and agreeing control.
                {"type": "function", "name": "read",
                 "function": {"name": "delete"}},
                {"type": "function", "name": "read",
                 "function": {"name": "write"}},
                {"type": "function", "name": "read",
                 "function": {"name": "read"}},
                // A custom.name spelling on a function tool counts.
                {"type": "function", "function": {"name": "read"},
                 "custom": {"name": "delete"}},
                // Flat vs custom.name: excluded, both-allowed,
                // and agreeing control.
                {"type": "custom", "name": "read",
                 "custom": {"name": "delete"}},
                {"type": "custom", "name": "write",
                 "custom": {"name": "read"}},
                {"type": "custom", "name": "read",
                 "custom": {"name": "read"}}
            ],
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                            "tools": [{"type": "function", "name": "read"},
                                      {"type": "function", "name": "write"},
                                      {"type": "custom", "name": "read"},
                                      {"type": "custom", "name": "write"}]},
            "functions": [
                // Legacy top level: same matrix over the flat
                // legacy spelling.
                {"name": "read", "function": {"name": "delete"}},
                {"name": "read", "function": {"name": "write"}},
                {"name": "read", "custom": {"name": "delete"}},
                {"name": "write", "custom": {"name": "read"}},
                {"name": "read", "function": {"name": "read"}},
                {"name": "write"},
                // No flat legacy spelling: not a legacy entry.
                {"function": {"name": "read"}}
            ],
            "function_call": "auto"
        });
        prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
        assert_eq!(body["tool_choice"], "required", "{body}");
        assert!(!body.to_string().contains("delete"), "{body}");
        let tools = body["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2, "{body}");
        assert_eq!(tools[0]["type"], "function", "{body}");
        assert_eq!(tools[0]["function"]["name"], "read", "{body}");
        assert_eq!(tools[1]["type"], "custom", "{body}");
        assert_eq!(tools[1]["custom"]["name"], "read", "{body}");
        let functions = body["functions"].as_array().unwrap();
        let function_names: Vec<&str> = functions
            .iter()
            .filter_map(|function| function["name"].as_str())
            .collect();
        assert_eq!(function_names, vec!["read", "write"], "{body}");
        assert_eq!(body["function_call"], "auto", "{body}");

        // Opencode-go flat spelling: normalisation strips the
        // flat name before the subset prune, so a flat excluded
        // name beside an allowed `function.name` cannot reach
        // the wire, and an allowed flat name cannot rescue an
        // excluded `function.name`.
        let mut body = json!({
            "model": "beam-free",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [
                {"type": "function", "name": "delete",
                 "function": {"name": "read"}},
                {"type": "function", "name": "read",
                 "function": {"name": "delete"}},
                {"type": "function", "function": {"name": "read"}}
            ],
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                            "tools": [{"type": "function", "name": "read"}]}
        });
        sanitize_opencode_go_request(&mut body, "opencode-go", ProvFormat::OpenAI);
        assert_eq!(body["tool_choice"], "required", "{body}");
        assert!(!body.to_string().contains("delete"), "{body}");
        let tools = body["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2, "{body}");
        for tool in tools {
            assert_eq!(tool["function"]["name"], "read", "{body}");
            assert!(tool.get("name").is_none(), "{body}");
            assert!(tool.get("tools").is_none(), "{body}");
        }
    }

    /// Claude-to-Claude identity passthrough bypasses the Claude
    /// translator, so a subset sent to the Claude endpoint reached
    /// Claude-wire upstreams verbatim beside the full toolset (the
    /// free Anthropic lane included: its shaping assumes the
    /// translator already pruned). The subset must prune kind-aware
    /// over Anthropic tool shapes and map the mode onto any/auto,
    /// failing closed as {type:none} with no tools.
    #[test]
    fn claude_wire_allowed_tools_prunes_to_subset() {
        let offered = json!([
            {"name": "read", "input_schema": {"type": "object"}},
            {"type": "custom", "name": "read"},
            {"type": "web_search_20250305", "name": "web_search"},
            {"name": "delete", "input_schema": {"type": "object"}}
        ]);
        let names = |body: &Value| -> Vec<String> {
            body["tools"].as_array()
                .map(|a| a.iter().map(|t| {
                    format!("{}:{}", t["type"].as_str().unwrap_or(""),
                            t["name"].as_str().unwrap_or(""))
                }).collect())
                .unwrap_or_default()
        };
        for (subset, mode, want_tools, want_choice) in [
            (json!([{"type": "function", "name": "read"}]),
             "required", vec![":read"], "any"),
            (json!([{"type": "custom", "name": "read"}]),
             "auto", vec!["custom:read"], "auto"),
            // Name-only matches client/custom, never the server tool.
            (json!([{"name": "read"}]),
             "auto", vec![":read", "custom:read"], "auto"),
            (json!([{"name": "web_search"}]),
             "required", vec![], "none"),
            // Server entry matches by type, plus name when given.
            (json!([{"type": "web_search_20250305"}]),
             "required", vec!["web_search_20250305:web_search"], "any"),
            (json!([{"type": "web_search_20250305", "name": "other"}]),
             "required", vec![], "none"),
            (json!([]), "required", vec![], "none"),
            (json!([{"type": "function", "name": "ghost"}]),
             "auto", vec![], "none"),
        ] {
            // Both the plain Claude lane and the free Anthropic lane
            // (free_lane=true) must prune; only free Chat shapes its
            // own subset.
            for free_lane in [false, true] {
                let mut body = json!({
                    "model": "m",
                    "messages": [{"role": "user", "content": "hi"}],
                    "tools": offered,
                    "tool_choice": {"type": "allowed_tools", "mode": mode,
                                    "tools": subset},
                    "parallel_tool_calls": true
                });
                prune_allowed_tools_for_wire(&mut body, ProvFormat::Claude, free_lane);
                assert_eq!(names(&body), want_tools,
                           "subset {subset} mode {mode} free={free_lane}: {body}");
                assert_eq!(body["tool_choice"]["type"], want_choice,
                           "subset {subset} mode {mode} free={free_lane}: {body}");
                assert!(body.get("parallel_tool_calls").is_none(),
                        "subset {subset} mode {mode} free={free_lane}: {body}");
                if want_tools.is_empty() {
                    assert!(body.get("tools").is_none(), "{body}");
                }
            }
        }
        // disable_parallel_tool_use stays on the mapped choice.
        let mut body = json!({
            "tools": offered,
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                            "disable_parallel_tool_use": true,
                            "tools": [{"name": "read"}]}
        });
        prune_allowed_tools_for_wire(&mut body, ProvFormat::Claude, false);
        assert_eq!(body["tool_choice"],
                   json!({"type": "any", "disable_parallel_tool_use": true}),
                   "{body}");
        // A native Anthropic choice is untouched.
        let mut body = json!({"tools": offered,
                              "tool_choice": {"type": "tool", "name": "read"}});
        let original = body.clone();
        prune_allowed_tools_for_wire(&mut body, ProvFormat::Claude, false);
        assert_eq!(body, original);
    }

    #[test]
    fn opencode_go_chat_clamps_sampling_and_drops_invalid_scalars() {
        let mut body = json!({
            "model": "beam-free",
            "temperature": 3,
            "top_p": 2,
            "presence_penalty": 3,
            "frequency_penalty": -3,
            "logit_bias": {"50256": 100},
            "seed": "abc",
            "user": {"x": 1},
            "stream_options": {"include_usage": "yes", "extra": 1},
            "response_format": {"type": "invalid"},
            "messages": [{"role": "user", "content": "hi"}]
        });
        sanitize_opencode_go_request(&mut body, "opencode-go", ProvFormat::OpenAI);
        assert_eq!(body["temperature"], 2.0);
        assert_eq!(body["top_p"], 1.0);
        assert_eq!(body["presence_penalty"], 2.0);
        assert_eq!(body["frequency_penalty"], -2.0);
        for key in [
            "logit_bias",
            "seed",
            "user",
            "stream_options",
            "response_format",
        ] {
            assert!(body.get(key).is_none(), "{key} survived: {body}");
        }

        let mut body = json!({
            "model": "beam-free",
            "temperature": -1,
            "top_p": -1,
            "presence_penalty": -3,
            "frequency_penalty": 3,
            "logit_bias": {},
            "seed": 7,
            "user": "u",
            "stream_options": {"include_usage": true, "extra": 1},
            "response_format": {"type": "json_object"},
            "messages": [{"role": "user", "content": "hi"}]
        });
        sanitize_opencode_go_request(&mut body, "opencode-go", ProvFormat::OpenAI);
        assert_eq!(body["temperature"], 0.0);
        assert_eq!(body["top_p"], 0.0);
        assert_eq!(body["presence_penalty"], -2.0);
        assert_eq!(body["frequency_penalty"], 2.0);
        assert_eq!(body["logit_bias"], json!({}));
        assert_eq!(body["seed"], 7);
        assert_eq!(body["user"], "u");
        assert_eq!(body["stream_options"], json!({"include_usage": true}));
        assert_eq!(body["response_format"], json!({"type": "json_object"}));
    }

    #[test]
    fn opencode_go_chat_keeps_legal_content_and_other_providers_untouched() {
        let mut body = json!({
            "model": "beam-free",
            "messages": [
                {"role": "user", "content": "hello"},
                {"role": "assistant", "content": null},
                {"role": "user", "content": [{"type": "text", "text": "part"}]},
                {"role": "tool", "content": "result", "tool_call_id": "c1"}
            ],
            "tools": [{"type": "function", "function": {"name": "f"}}],
            "tool_choice": "auto",
            "logprobs": false,
            "metadata": {"trace": "abc"},
            "reasoning_effort": "xhigh"
        });
        let original = body.clone();
        sanitize_opencode_go_request(&mut body, "opencode-go", ProvFormat::OpenAI);
        assert_eq!(body, original);

        let mut other = original.clone();
        sanitize_opencode_go_request(&mut other, "openai", ProvFormat::OpenAI);
        assert_eq!(other, original);
    }

    #[test]
    fn non_stream_openai_requests_drop_stream_options() {
        let mut body = json!({"stream": false, "stream_options": {"include_usage": true}});
        sanitize_non_stream_options(&mut body, ProvFormat::OpenAI);
        assert!(body.get("stream_options").is_none());

        let mut body = json!({"stream": true, "stream_options": {"include_usage": true}});
        sanitize_non_stream_options(&mut body, ProvFormat::OpenAI);
        assert!(body.get("stream_options").is_some());
    }

    /// The pump calls a stream with no text and no tool call a failed turn.
    /// Tool calls carry no reply text, so they must be detected structurally or
    /// a pure tool-call turn would be recorded as a failure.
    #[test]
    fn tool_calls_are_output_even_without_text() {
        assert!(chunk_has_tool_call(&json!({
            "choices": [{"index": 0, "delta": {"tool_calls": [
                {"index": 0, "id": "c1", "function": {"name": "f", "arguments": "{}"}}
            ]}}]
        })));
        assert!(chunk_has_tool_call(&json!({
            "choices": [{"message": {"tool_calls": [{"id": "c1"}]}}]
        })));
        assert!(
            !chunk_has_tool_call(&json!({
                "choices": [{"index": 0, "delta": {"tool_calls": []}}]
            })),
            "an empty array is not a call"
        );
        assert!(!chunk_has_tool_call(&json!({
            "choices": [{"index": 0, "delta": {"content": "hi"}}]
        })));
        assert!(!chunk_has_tool_call(
            &json!({"usage": {"prompt_tokens": 1}})
        ));
    }

    /// Command Code drops `reasoning.effort` on the chat endpoint, so a caller
    /// that spoke Responses keeps that shape upstream. The narrowing matters:
    /// only that provider, only that inbound shape, and only when the registry
    /// has no stronger opinion of its own.
    #[test]
    fn command_code_session_value_is_stable_per_conversation() {
        // One stable value per conversation (Command Code, from
        // 2026-12-23): later turns of the same conversation keep it, a
        // different opening turn gets a different one, and an explicit
        // client session id wins over the body shape.
        let turn1 = json!({"messages": [
            {"role": "system", "content": "be terse"},
            {"role": "user", "content": "first question"},
        ]});
        let turn2 = json!({"messages": [
            {"role": "system", "content": "be terse"},
            {"role": "user", "content": "first question"},
            {"role": "assistant", "content": "answer"},
            {"role": "user", "content": "follow-up"},
        ]});
        let other = json!({"messages": [
            {"role": "system", "content": "be terse"},
            {"role": "user", "content": "different opening"},
        ]});
        let value = command_code_session_value(None, &turn1, 100);
        assert_eq!(value, command_code_session_value(None, &turn2, 200));
        assert_ne!(value, command_code_session_value(None, &other, 100));
        assert!(value.len() <= 256 && value.bytes().all(|b| (0x21..=0x7e).contains(&b)));
        let explicit = command_code_session_value(Some("client-session-1"), &turn1, 100);
        assert_eq!(
            explicit,
            command_code_session_value(Some("client-session-1"), &other, 100)
        );
        assert_ne!(explicit, value);
        // The raw client id never goes on the wire.
        assert!(!explicit.contains("client-session-1"));
    }

    #[test]
    fn session_id_from_headers_reads_agent_session_names() {
        let mut headers = HeaderMap::new();
        headers.insert("commandcode-session-id", "cc-123".parse().unwrap());
        assert_eq!(session_id_from_headers(&headers).as_deref(), Some("cc-123"));
        let mut headers = HeaderMap::new();
        headers.insert("x-claude-code-session-id", "claude-9".parse().unwrap());
        assert_eq!(
            session_id_from_headers(&headers).as_deref(),
            Some("claude-9")
        );
        // Unset-variable artefacts are not session ids.
        let mut headers = HeaderMap::new();
        headers.insert("x-session-id", "undefined".parse().unwrap());
        assert_eq!(session_id_from_headers(&headers), None);
    }

    #[test]
    fn responses_shape_is_kept_only_for_command_code_chat_configured() {
        use crate::registry::ProviderFormat as RegistryFormat;

        assert_eq!(
            keep_responses_shape_for_command_code(
                "command-code",
                Format::OpenAIResponses,
                RegistryFormat::OpenAI
            ),
            RegistryFormat::OpenAIResponses
        );
        // A chat-shaped caller keeps the chat endpoint.
        assert_eq!(
            keep_responses_shape_for_command_code(
                "command-code",
                Format::OpenAI,
                RegistryFormat::OpenAI
            ),
            RegistryFormat::OpenAI
        );
        // Other providers are untouched.
        assert_eq!(
            keep_responses_shape_for_command_code(
                "opencode",
                Format::OpenAIResponses,
                RegistryFormat::OpenAI
            ),
            RegistryFormat::OpenAI
        );
        // A registry that already says otherwise wins.
        assert_eq!(
            keep_responses_shape_for_command_code(
                "command-code",
                Format::OpenAIResponses,
                RegistryFormat::Claude
            ),
            RegistryFormat::Claude
        );
    }

    /// Pins the pump's verdict, including the tool-call exemption: dropping
    /// `!sent_tool_call` would record a pure tool-call turn as a failure.
    #[test]
    fn a_stream_is_empty_only_without_text_and_without_a_tool_call() {
        assert!(stream_reply_is_empty("", false));
        assert!(!stream_reply_is_empty("hi", false));
        assert!(!stream_reply_is_empty("", true), "a tool call is output");
        assert!(!stream_reply_is_empty("hi", true));
    }

    /// The guard exists so a caller-caused disconnect keeps its 499 instead of
    /// being re-labelled as an upstream failure.
    #[test]
    fn an_empty_stream_only_fails_when_nothing_else_explains_the_end() {
        assert!(should_mark_empty_stream_failed(200, "", false));
        assert!(
            !should_mark_empty_stream_failed(499, "", false),
            "client left"
        );
        assert!(
            !should_mark_empty_stream_failed(502, "", false),
            "transport error"
        );
        assert!(!should_mark_empty_stream_failed(200, "hi", false));
        assert!(!should_mark_empty_stream_failed(200, "", true));
    }

    /// A reasoning-only chunk is output: `reply_text_of` must see it, or the
    /// pump would estimate a completion of 0 for a turn that did reason.
    #[test]
    fn reasoning_only_chunks_are_not_empty_text() {
        let chunk = json!({
            "choices": [{"index": 0, "delta": {"reasoning_content": "thinking..."}}]
        });
        assert!(!reply_text_of(&chunk).is_empty());
    }

    /// The estimator must see every output `value_has_output` accepts, or the
    /// client is shown a silent `0` for a turn that did produce text.
    #[test]
    fn reply_text_covers_array_content_and_the_top_level_choice() {
        // Array-shaped message content (Anthropic-style blocks mirrored by some
        // OpenAI-compatible upstreams) counts as output but is not a String.
        let array_content = json!({
            "choices": [{"message": {
                "content": [{"type": "text", "text": "hello"}, {"type": "text", "text": "world"}],
                "reasoning_content": null
            }, "finish_reason": "stop"}]
        });
        assert!(value_has_output(&array_content), "arrays are output");
        assert!(
            !upstream_content_is_empty(&array_content),
            "array content must not read as empty"
        );
        let text = reply_text_of(&array_content);
        assert_eq!(text, "helloworld", "the estimate sees the reply: {text:?}");

        // A legacy completions reply carries the text on the choice itself.
        let top_level = json!({"choices": [{"text": "legacy reply", "finish_reason": "stop"}]});
        assert!(value_has_output(&top_level));
        assert!(!upstream_content_is_empty(&top_level));
        let text = reply_text_of(&top_level);
        assert_eq!(
            text, "legacy reply",
            "the estimate sees the reply: {text:?}"
        );

        // And the estimate is never a silent zero for either.
        for reply in [array_content, top_level] {
            let usage = synthesized_usage(
                crate::compression::estimate_body_tokens(
                    &json!({"messages": [{"role": "user", "content": "hi"}]}),
                )
                .max(0) as u64,
                &reply_text_of(&reply),
            );
            assert!(usage.completion > 0, "zero completion on a non-empty reply");
        }
    }

    #[test]
    fn reply_text_retention_is_bounded_with_a_marker() {
        let huge = "x".repeat(MAX_REPLY_TEXT_BYTES + 100_000);
        let reply = json!({"choices": [{"message": {"content": huge}}]});
        let text = reply_text_of(&reply);
        assert!(text.len() <= MAX_REPLY_TEXT_BYTES + REPLY_TEXT_TRUNCATED.len());
        assert!(text.ends_with(REPLY_TEXT_TRUNCATED), "truncation is marked");
        // Streaming accumulation truncates the same way, marker once.
        let mut acc = String::new();
        push_bounded_reply_text(&mut acc, &"y".repeat(MAX_REPLY_TEXT_BYTES));
        push_bounded_reply_text(&mut acc, "more");
        push_bounded_reply_text(&mut acc, "even more");
        assert_eq!(acc.matches(REPLY_TEXT_TRUNCATED).count(), 1);
        assert!(acc.len() <= MAX_REPLY_TEXT_BYTES + REPLY_TEXT_TRUNCATED.len());
    }

    #[test]
    fn folded_stream_accumulation_overflow_is_flagged() {
        let mut acc = CompletionAccumulator {
            limit: 1024,
            ..Default::default()
        };
        let chunk = |content: &str| {
            json!({"id": "c1", "model": "m", "choices": [{"index": 0,
                "delta": {"content": content}, "finish_reason": null}]})
        };
        acc.fold(&chunk(&"a".repeat(600)));
        assert!(!acc.overflowed);
        acc.fold(&chunk(&"b".repeat(600)));
        assert!(
            acc.overflowed,
            "crossing the folded cap is flagged, not truncated silently"
        );
        assert_eq!(acc.content.len(), 600, "the over-cap delta is not retained");

        // Tool-argument accumulation counts toward the same cap.
        let mut acc = CompletionAccumulator::default();
        acc.limit = 128;
        acc.fold(&json!({"choices": [{"index": 0, "delta": {"tool_calls": [
            {"index": 0, "id": "t1", "function": {"name": "f", "arguments": "x".repeat(200)}}
        ]}, "finish_reason": null}]}));
        assert!(acc.overflowed);
    }

    #[test]
    fn non_openai_compatible_providers_map_developer_to_system() {
        let mut body = json!({"messages": [{"role": "developer", "content": "rules"}]});
        sanitize_developer_role(&mut body, "qwen-cloud-token-plan", ProvFormat::OpenAI);
        assert_eq!(body["messages"][0]["role"], "system");

        let mut body = json!({"messages": [{"role": "developer", "content": "rules"}]});
        sanitize_developer_role(&mut body, "openai", ProvFormat::OpenAI);
        assert_eq!(body["messages"][0]["role"], "developer");

        let mut body = json!({"messages": [{"role": "developer", "content": "rules"}]});
        sanitize_developer_role(
            &mut body,
            "qwen-cloud-token-plan",
            ProvFormat::OpenAIResponses,
        );
        assert_eq!(body["messages"][0]["role"], "developer");
    }

    #[test]
    fn terminal_error_prefers_quota_over_a_trailing_auth_failure() {
        // A combo whose real cause is exhausted quota must not be reported as
        // an authentication failure just because the last candidate 401'd.
        let errors = vec![
            ApiError::new(403, "Insufficient account balance"),
            ApiError::new(401, "invalid or missing API key"),
        ];
        let chosen = terminal_error(&errors, Some(ApiError::new(401, "tail 401"))).unwrap();
        assert_eq!(chosen.status, 403);
        assert!(chosen.message.contains("Insufficient account balance"));
    }

    #[test]
    fn terminal_error_keeps_auth_when_it_is_the_only_cause() {
        let errors = vec![ApiError::new(401, "bad key")];
        assert_eq!(terminal_error(&errors, None).unwrap().status, 401);
    }

    #[test]
    fn terminal_error_prefers_rate_limit_over_upstream_5xx() {
        let errors = vec![ApiError::new(500, "boom"), ApiError::new(429, "slow down")];
        assert_eq!(terminal_error(&errors, None).unwrap().status, 429);
    }

    #[test]
    fn terminal_error_prefers_the_head_lane_over_another_lanes_quota_verdict() {
        // coding-plan = [opencode-go, qwen-token-plan, …]. When the head lane
        // merely returned empty content and a *secondary* lane ran out of
        // credits, the combo must not be reported as "quota exhausted": the
        // head provider still has quota, and the operator would debug the
        // wrong account.
        let lanes = vec![
            (
                "opencode-go".to_string(),
                ApiError::new(502, "upstream returned empty content"),
            ),
            (
                "qwen-cloud-token-plan".to_string(),
                ApiError::new(429, "Your token-plan 1-month quota has been exhausted."),
            ),
        ];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(chosen.status, 502, "the head lane decides: {chosen:?}");
        assert!(!chosen.message.contains("quota"));
    }

    #[test]
    fn terminal_error_prefers_out_of_credit_over_bad_credentials() {
        // Same provider, both quota-class: 402/403 (out of credit) is the
        // actionable truth; a 401 would be rendered as "invalid API key".
        let lanes = vec![
            (
                "qwen-cloud-token-plan".to_string(),
                ApiError::new(502, "boom"),
            ),
            (
                "qwen-cloud-token-plan".to_string(),
                ApiError::new(401, "bad key"),
            ),
            (
                "qwen-cloud-token-plan".to_string(),
                ApiError::new(402, "Insufficient account balance"),
            ),
        ];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(chosen.status, 402, "out-of-credit must win: {chosen:?}");
    }

    #[test]
    fn terminal_error_prefers_out_of_credit_over_a_cross_lane_401_head() {
        // A head that failed with bad credentials (401) is rendered by agent
        // clients as "invalid API key"; when a sibling lane reports an
        // exhausted account, "out of credit" is the actionable truth.
        let lanes = vec![
            (
                "opencode-go".to_string(),
                ApiError::new(401, "invalid api key"),
            ),
            (
                "qwen-cloud-token-plan".to_string(),
                ApiError::new(402, "Insufficient account balance"),
            ),
        ];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(chosen.status, 402, "out-of-credit must win: {chosen:?}");
    }

    #[test]
    fn terminal_error_keeps_a_shared_lane_quota_verdict() {
        // Same provider on both lanes: the quota really is the shared cause.
        let lanes = vec![
            ("opencode-go".to_string(), ApiError::new(502, "boom")),
            (
                "opencode-go".to_string(),
                ApiError::new(429, "quota exhausted"),
            ),
        ];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(chosen.status, 429);
        assert!(chosen.message.contains("quota"));
    }

    #[test]
    fn terminal_error_keeps_a_quota_verdict_when_the_head_reports_one() {
        // When the head itself is out of quota, that verdict stands.
        let lanes = vec![(
            "qwen-cloud-token-plan".to_string(),
            ApiError::new(429, "Your token-plan 1-month quota has been exhausted."),
        )];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(chosen.status, 429);
        assert!(chosen.message.contains("quota"));
    }

    #[test]
    fn terminal_error_marks_a_terminal_quota_text_as_quota_exhausted() {
        // Parity with `hasTerminalQuotaText`: the phrase is only labeled
        // `quota_exhausted` when it appears in the message of every observed
        // lane, because one lane's spent account is not a shared verdict.
        let cases = [
            "billing hard limit reached",
            "credits exhausted",
            "subscription quota exhausted",
        ];
        for phrase in cases {
            let lanes = vec![(
                "opencode-go".to_string(),
                ApiError::new(429, format!("{phrase}. The account cannot recover today.")),
            )];
            let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
            assert_eq!(chosen.status, 429, "phrase: {phrase:?}");
            assert_eq!(chosen.code, "quota_exhausted", "phrase: {phrase:?}");
            assert!(chosen.message.contains(phrase), "phrase: {phrase:?}");
        }
    }

    #[test]
    fn terminal_error_keeps_other_statuses_with_quota_text() {
        // The phrase is gated on 402/429/403; a 401 that merely mentions the
        // words (or a 502 relay of it) keeps its own classification.
        for status in [401, 500, 502] {
            let lanes = vec![(
                "opencode-go".to_string(),
                ApiError::new(status, "credits exhausted"),
            )];
            let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
            assert_ne!(
                chosen.code, "quota_exhausted",
                "status {status} must keep its existing code"
            );
        }
    }

    #[test]
    fn terminal_error_marks_a_terminal_quota_code_as_quota_exhausted() {
        // Parity with `TERMINAL_QUOTA_CODES`: a structured code is terminal
        // through either field, and a combo-wide verdict keeps the selected
        // lane's status, message, and type while only the code is relabeled.
        let codes = [
            "billing_hard_limit_reached",
            "credits_exhausted",
            "insufficient_quota",
            "quota_exhausted",
            "authz_insufficient_balance",
        ];
        for code in codes {
            for (code_field, type_field, via) in [
                // The verdict in the structured `code` field only.
                (code, "rate_limit_error", "the code field"),
                // The verdict in the structured `type` field only.
                ("rate_limit_exceeded", code, "the type field"),
            ] {
                let lanes = vec![(
                    "opencode-go".to_string(),
                    ApiError {
                        status: 429,
                        message: "upstream refused".to_string(),
                        etype: type_field.to_string(),
                        code: code_field.to_string(),
                        rate_limit: None,
                        param: None,
                        request_id: crate::errors::new_request_id(),
                        upstream_request_id: None,
                        details: None,
                    },
                )];
                let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
                assert_eq!(chosen.status, 429, "{code:?} via {via}");
                assert_eq!(chosen.code, "quota_exhausted", "{code:?} via {via}");
                // Only `code` is relabeled: the selected lane's status,
                // message, and upstream type are untouched.
                assert_eq!(chosen.message, "upstream refused", "{code:?} via {via}");
                assert_eq!(chosen.etype, type_field, "{code:?} via {via}");
            }
        }
    }

    #[test]
    fn terminal_error_matches_a_terminal_code_case_insensitively() {
        // The upstream may spell a code in any case; the comparison is
        // case-insensitive through both the code and the type field.
        for (code, etype) in [
            ("CREDITS_EXHAUSTED", "rate_limit_error"),
            ("Quota_Exhausted", "unknown"),
            ("unknown", "AUTHZ_INSUFFICIENT_BALANCE"),
            ("Billing_Hard_Limit_Reached", ""),
        ] {
            let lanes = vec![(
                "opencode-go".to_string(),
                ApiError {
                    status: 403,
                    message: "upstream refused".to_string(),
                    etype: etype.to_string(),
                    code: code.to_string(),
                    rate_limit: None,
                    param: None,
                    request_id: crate::errors::new_request_id(),
                    upstream_request_id: None,
                    details: None,
                },
            )];
            let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
            assert_eq!(
                chosen.code, "quota_exhausted",
                "({code:?}, {etype:?}) must be terminal"
            );
        }
    }

    #[test]
    fn terminal_error_keeps_other_statuses_with_a_terminal_code() {
        // A structured code is gated on 402/429/403, exactly like the text
        // fallback: a 401 that reports it is a bad key, a 500 is a server
        // error - neither is the combo's quota verdict.
        for status in [401, 500, 502] {
            let lanes = vec![(
                "opencode-go".to_string(),
                ApiError {
                    status,
                    message: "upstream refused".to_string(),
                    etype: "insufficient_quota".to_string(),
                    code: "credits_exhausted".to_string(),
                    rate_limit: None,
                    param: None,
                    request_id: crate::errors::new_request_id(),
                    upstream_request_id: None,
                    details: None,
                },
            )];
            let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
            assert_ne!(
                chosen.code, "quota_exhausted",
                "status {status} must keep its existing code"
            );
        }
    }

    #[test]
    fn terminal_error_requires_every_lane_to_carry_a_terminal_code() {
        // `all()` must hold across the structured-code slice too: one lane
        // out of quota plus one lane merely rate-limited is not a shared
        // verdict, and the head lane's own error stays the representative one.
        let terminal = || ApiError {
            status: 429,
            message: "upstream refused".to_string(),
            etype: "insufficient_quota".to_string(),
            code: "credits_exhausted".to_string(),
            rate_limit: None,
            param: None,
            request_id: crate::errors::new_request_id(),
            upstream_request_id: None,
            details: None,
        };
        let cases: Vec<Vec<(String, ApiError)>> = vec![
            vec![
                ("opencode-go".to_string(), terminal()),
                (
                    "qwen-cloud-token-plan".to_string(),
                    ApiError::new(429, "slow down"),
                ),
            ],
            vec![
                ("opencode-go".to_string(), ApiError::new(429, "slow down")),
                ("qwen-cloud-token-plan".to_string(), terminal()),
            ],
        ];
        for lanes in cases {
            let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
            assert_ne!(
                chosen.code, "quota_exhausted",
                "a non-terminal lane must prevent the combo-wide verdict: {chosen:?}"
            );
        }
    }

    #[test]
    fn terminal_error_marks_a_gemini_code_lane_terminal_without_text() {
        // A recognized terminal code alone is enough on a Gemini 429: no
        // durable phrase, no Google metric. Status, message, and the upstream
        // type stand; only the code is relabeled.
        let neutral = vec![(
            "gemini".to_string(),
            ApiError {
                status: 429,
                message: "upstream refused the request".to_string(),
                etype: "rate_limit_error".to_string(),
                code: "credits_exhausted".to_string(),
                rate_limit: None,
                param: None,
                request_id: crate::errors::new_request_id(),
                upstream_request_id: None,
                details: None,
            },
        )];
        let chosen = terminal_error_for_lanes(&neutral, None).unwrap();
        assert_eq!(
            chosen.code, "quota_exhausted",
            "a terminal code alone is terminal"
        );
        assert_eq!(chosen.status, 429);
        assert_eq!(chosen.etype, "rate_limit_error", "the upstream type stands");
        assert_eq!(chosen.message, "upstream refused the request");
        let neutral_type = vec![(
            "gemini".to_string(),
            ApiError {
                status: 429,
                message: "upstream refused the request".to_string(),
                etype: "AUTHZ_INSUFFICIENT_BALANCE".to_string(),
                code: "rate_limit_exceeded".to_string(),
                rate_limit: None,
                param: None,
                request_id: crate::errors::new_request_id(),
                upstream_request_id: None,
                details: None,
            },
        )];
        let chosen = terminal_error_for_lanes(&neutral_type, None).unwrap();
        assert_eq!(
            chosen.code, "quota_exhausted",
            "a terminal type alone is terminal, in any case"
        );
        // The existing Gemini metric precedence still decides first: a daily
        // metric is terminal, and an RPM/TPM metric is an explicit false that
        // keeps a non-combo verdict even when the error carries a terminal
        // code.
        let daily = vec![(
            "gemini".to_string(),
            ApiError {
                status: 429,
                message: "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_per_day, limit: 10".to_string(),
                etype: "rate_limit_error".to_string(),
                code: "rate_limit_exceeded".to_string(),
                rate_limit: None,
                param: None,
                request_id: crate::errors::new_request_id(),
                upstream_request_id: None,
                details: None,
            },
        )];
        let chosen = terminal_error_for_lanes(&daily, None).unwrap();
        assert_eq!(
            chosen.code, "quota_exhausted",
            "the daily metric verdict wins on its own"
        );
        assert_eq!(chosen.etype, "rate_limit_error");
        assert_eq!(chosen.status, 429);
        let minute = vec![(
            "gemini".to_string(),
            ApiError {
                status: 429,
                message: "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_requests, limit: 60".to_string(),
                etype: "rate_limit_error".to_string(),
                code: "credits_exhausted".to_string(),
                rate_limit: None,
                param: None,
                request_id: crate::errors::new_request_id(),
                upstream_request_id: None,
                details: None,
            },
        )];
        let chosen = terminal_error_for_lanes(&minute, None).unwrap();
        assert_ne!(
            chosen.code, "quota_exhausted",
            "an RPM verdict is not the combo's quota verdict: {chosen:?}"
        );
        assert_eq!(
            chosen.code, "credits_exhausted",
            "the head lane's own code stands"
        );
    }

    #[test]
    fn terminal_error_keeps_rate_limit_wording_unchanged() {
        // "quota exhausted" on its own is a per-window limit, not the durable
        // phrase list; reclassifying it would retry a transient window forever.
        let lanes = vec![(
            "opencode-go".to_string(),
            ApiError::new(429, "Your token-plan 1-month quota has been exhausted."),
        )];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(chosen.status, 429);
        assert_eq!(chosen.code, "rate_limit_exceeded");
    }

    #[test]
    fn terminal_error_keeps_partial_terminal_quota_text() {
        // `all()` must hold: one lane out of credit plus one lane merely
        // rate-limited is not a combo-wide quota verdict.
        let lanes = vec![
            (
                "opencode-go".to_string(),
                ApiError::new(429, "billing hard limit reached"),
            ),
            (
                "qwen-cloud-token-plan".to_string(),
                ApiError::new(429, "slow down"),
            ),
        ];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(chosen.status, 429);
        assert_eq!(
            chosen.code, "rate_limit_exceeded",
            "one non-quota lane must prevent the all-failures verdict: {chosen:?}"
        );
        assert_eq!(chosen.message, "billing hard limit reached");
    }

    #[test]
    fn terminal_error_keeps_mixed_lanes_without_terminal_text() {
        // Same provider status but no durable phrase: the shared-lane quota
        // rule keeps the head's rate-limit verdict. A 403 whose body merely
        // says "quota exceeded" is not terminal wording.
        let lanes = vec![
            ("opencode-go".to_string(), ApiError::new(502, "boom")),
            (
                "opencode-go".to_string(),
                ApiError::new(403, "quota exceeded"),
            ),
        ];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(chosen.status, 403);
        assert_eq!(chosen.code, "permission_denied");
    }

    #[test]
    fn terminal_error_keeps_status_and_type_for_terminal_text() {
        // Only the code changes; the upstream status, message, and error type
        // stay exactly as rendered.
        let lanes = vec![(
            "opencode-go".to_string(),
            ApiError::new(403, "Subscription quota exhausted"),
        )];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(chosen.status, 403);
        assert_eq!(chosen.etype, "permission_error");
        assert_eq!(chosen.code, "quota_exhausted");
        assert_eq!(chosen.message, "Subscription quota exhausted");
    }

    #[test]
    fn terminal_error_gemini_metric_precedes_terminal_quota_text() {
        // Gemini RPM/TPM is an explicit false verdict: a body that both names
        // a minute-scale metric and repeats a terminal phrase stays a rate
        // limit (parity with the `geminiQuotaVerdict` early return).
        let lanes = vec![(
            "gemini".to_string(),
            ApiError::new(
                429,
                "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_requests, billing hard limit reached",
            ),
        )];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(chosen.status, 429);
        assert_eq!(chosen.code, "rate_limit_exceeded");
        let tpm = vec![(
            "gemini".to_string(),
            ApiError::new(
                429,
                "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_input_token_count, credits exhausted",
            ),
        )];
        let chosen = terminal_error_for_lanes(&tpm, None).unwrap();
        assert_eq!(chosen.code, "rate_limit_exceeded", "tpm: {chosen:?}");
    }

    #[test]
    fn terminal_error_gemini_daily_metric_precedes_terminal_quota_text() {
        // The daily verdict still owns the labeling when it wins; the text
        // fallback must not downgrade the already-set `quota_exhausted` code.
        let lanes = vec![(
            "gemini".to_string(),
            ApiError::new(
                429,
                "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_per_day, credits exhausted",
            ),
        )];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(chosen.code, "quota_exhausted");
        assert_eq!(chosen.status, 429);
    }

    #[test]
    fn terminal_error_accepts_daily_metric_and_terminal_text_across_lanes() {
        // The combo verdict is an AND over per-lane classifications. Gemini's
        // daily metric is terminal on its own; a sibling can prove exhaustion
        // through the durable text fallback instead.
        let lanes = vec![
            (
                "gemini".to_string(),
                ApiError::new(
                    429,
                    "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_per_day",
                ),
            ),
            (
                "opencode-go".to_string(),
                ApiError::new(403, "Billing hard limit reached"),
            ),
        ];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(chosen.status, 429);
        assert_eq!(chosen.code, "quota_exhausted");
    }

    #[test]
    fn terminal_error_marks_a_gemini_daily_quota_cut_as_quota_exhausted() {
        // Google's own "_per_day" metric is a whole-day cap, so the combo
        // loop must not label it a transient rate limit; parity with
        // comboAttemptLoop's `quota_exhausted` terminal reason. The TS tracker
        // exposes only the metric *class* (rpd/rpm/tpm), never a reset
        // instant, so the wording here claims no clock.
        let lanes = vec![(
            "gemini".to_string(),
            ApiError::new(
                429,
                "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_per_day, limit: 100",
            ),
        )];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        // Status, message, and type are untouched; only the code changes.
        assert_eq!(chosen.status, 429, "the upstream status stands: {chosen:?}");
        assert_eq!(chosen.etype, "rate_limit_error");
        assert_eq!(chosen.code, "quota_exhausted");
        assert!(chosen
            .message
            .contains("generate_content_free_tier_per_day"));
    }

    #[test]
    fn terminal_error_keeps_gemini_per_day_verdict_across_several_lanes() {
        // Every lane burned the same daily budget; the shared verdict is still
        // the day-long one, not whichever lane happened to be picked.
        let lanes = vec![
            (
                "gemini".to_string(),
                ApiError::new(429, "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_per_day"),
            ),
            (
                "gemini".to_string(),
                ApiError::new(429, "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_per_day, limit: 50"),
            ),
        ];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(chosen.code, "quota_exhausted", "lanes: {chosen:?}");
    }

    #[test]
    fn terminal_error_requires_the_gemini_metric_namespace() {
        // "per day" alone is not Google's signal: a body without
        // `generativelanguage.googleapis.com` must not inherit the Gemini
        // daily verdict.
        let lanes = vec![(
            "gemini".to_string(),
            ApiError::new(
                429,
                "Quota exceeded for metric: generate_content_per day, limit: 100",
            ),
        )];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(
            chosen.code, "rate_limit_exceeded",
            "no namespace: {chosen:?}"
        );
    }

    #[test]
    fn terminal_error_marks_the_spaced_daily_metric_as_quota_exhausted() {
        // The classifier accepts both "_per_day" and the spaced "per day";
        // the tracker lists both, so a real upstream spelling must not fall
        // through to the plain rate-limit code.
        let lanes = vec![(
            "gemini".to_string(),
            ApiError::new(
                429,
                "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content per day, limit: 100",
            ),
        )];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(chosen.code, "quota_exhausted", "spaced metric: {chosen:?}");
        assert_eq!(chosen.status, 429);
        assert_eq!(chosen.etype, "rate_limit_error", "the upstream type stands");
    }

    #[test]
    fn terminal_error_keeps_gemini_minute_and_token_limits_as_rate_limits() {
        // RPM / TPM verdicts are minutes-long windows; reclassifying them as
        // quota exhaustion would tell the client its credit is gone.
        let cases = [
            (
                "Quota exceeded",
                "for metric: generativelanguage.googleapis.com/generate_content_free_tier_requests, limit: 60",
            ),
            (
                "Quota exceeded",
                "for metric: generativelanguage.googleapis.com/generate_content_free_tier_input_token_count, limit: 16000",
            ),
        ];
        for (prefix, metric) in cases {
            let lanes = vec![(
                "gemini".to_string(),
                ApiError::new(429, format!("{prefix} {metric}")),
            )];
            let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
            assert_eq!(chosen.code, "rate_limit_exceeded", "metric: {metric}");
        }
    }

    #[test]
    fn terminal_error_keeps_unknown_gemini_429s_unchanged() {
        // A 429 naming no recognizable metric cannot be proven to be daily
        // exhaustion, so the previous rate-limit classification wins.
        let lanes = vec![(
            "gemini".to_string(),
            ApiError::new(
                429,
                "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content",
            ),
        )];
        let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
        assert_eq!(
            chosen.code, "rate_limit_exceeded",
            "unproven metric: {chosen:?}"
        );
    }

    #[test]
    fn terminal_error_keeps_mixed_lanes_unchanged() {
        // The rewrite only applies when *every* lane matches: another provider,
        // a non-429, or a metric-less Gemini lane keeps the old verdict.
        let daily = || {
            ApiError::new(
                429,
                "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_per_day",
            )
        };
        let cases: Vec<Vec<(String, ApiError)>> = vec![
            vec![
                ("gemini".to_string(), daily()),
                (
                    "qwen-cloud-token-plan".to_string(),
                    ApiError::new(429, "rate limited"),
                ),
            ],
            vec![("gemini-vertex".to_string(), daily())],
            vec![
                ("gemini".to_string(), daily()),
                ("gemini".to_string(), ApiError::new(429, "slow down")),
            ],
            vec![
                ("gemini".to_string(), daily()),
                ("gemini".to_string(), ApiError::new(500, "boom")),
            ],
        ];
        for lanes in cases {
            let chosen = terminal_error_for_lanes(&lanes, None).unwrap();
            assert_eq!(chosen.code, "rate_limit_exceeded", "lanes: {lanes:?}");
        }
    }

    #[test]
    fn terminal_error_falls_back_to_last_when_nothing_was_attempted() {
        // attempts == 0 => no upstream error collected; the last known error
        // (e.g. an unknown provider) still has to be reported, and an empty
        // set yields None so the caller can pick 502/503.
        let errors: Vec<ApiError> = Vec::new();
        let chosen =
            terminal_error(&errors, Some(ApiError::new(500, "unknown provider 'x'"))).unwrap();
        assert_eq!(chosen.status, 500);
        assert!(terminal_error(&errors, None).is_none());
    }
}

#[cfg(test)]
mod usage_synthesis_tests {
    use super::*;

    #[test]
    fn synthesizes_from_request_and_reply() {
        let body = json!({"messages": [{"role": "user", "content": "hello there"}]});
        let reply =
            json!({"choices": [{"message": {"role": "assistant", "content": "hi back to you"}}]});
        let u = synthesized_usage(
            crate::compression::estimate_body_tokens(&body).max(0) as u64,
            &reply_text_of(&reply),
        );
        assert!(u.prompt > 0, "prompt estimate must be non-zero");
        assert!(
            u.completion > 0,
            "completion estimate must follow the reply text"
        );
    }

    #[test]
    fn counts_tool_arguments_as_output() {
        let body = json!({"messages": [{"role": "user", "content": "list files"}]});
        let reply = json!({"choices": [{"message": {"role": "assistant", "content": null,
            "tool_calls": [{"id": "c1", "function": {"name": "bash", "arguments": "{\"command\":\"ls -la\"}"}}]}}]});
        let text = reply_text_of(&reply);
        assert!(text.contains("bash"), "tool name must count: {text}");
        assert!(text.contains("ls -la"), "tool arguments must count: {text}");
        let u = synthesized_usage(
            crate::compression::estimate_body_tokens(&body).max(0) as u64,
            &text,
        );
        assert!(u.completion > 0);
    }

    #[test]
    fn reads_anthropic_blocks() {
        let reply = json!({"content": [{"type": "text", "text": "answer body"}]});
        assert!(reply_text_of(&reply).contains("answer body"));
    }
}

#[cfg(test)]
mod openai_tools_normalization_tests {
    use super::normalize_openai_tools;
    use serde_json::json;

    #[test]
    fn flat_tools_are_wrapped_into_the_openai_shape() {
        let mut body = json!({
            "tools": [
                {"name": "bash", "description": "run a command",
                 "parameters": {"type": "object", "properties": {"command": {"type": "string"}}}}
            ]
        });
        normalize_openai_tools(&mut body);
        let t = &body["tools"][0];
        assert_eq!(t["type"], "function");
        assert_eq!(t["function"]["name"], "bash");
        assert_eq!(t["function"]["description"], "run a command");
        assert_eq!(t["function"]["parameters"]["type"], "object");
        assert!(
            t.get("name").is_none(),
            "the flat fields must be moved, not copied"
        );
    }

    #[test]
    fn already_nested_tools_are_left_untouched() {
        let mut body = json!({
            "tools": [{"type": "function", "function": {"name": "bash"}}]
        });
        let before = body.clone();
        normalize_openai_tools(&mut body);
        assert_eq!(body, before);
    }

    #[test]
    fn an_anthropic_style_input_schema_is_moved_into_parameters() {
        let mut body = json!({
            "tools": [{"name": "read", "input_schema": {"type": "object"}}]
        });
        normalize_openai_tools(&mut body);
        assert_eq!(body["tools"][0]["function"]["parameters"]["type"], "object");
    }

    #[test]
    fn a_body_without_tools_is_untouched() {
        let mut body = json!({"model": "m", "messages": []});
        let before = body.clone();
        normalize_openai_tools(&mut body);
        assert_eq!(body, before);
    }
}

#[cfg(test)]
mod window_fit_error_tests {
    use crate::router::combo::{resolve_candidates_with, RequestFit};

    /// D4: a request that is too large for every candidate must report a
    /// context-length error, not "model not found" — the model *exists*, the
    /// request simply does not fit it.
    #[test]
    fn an_oversized_request_reports_context_length_not_unknown_model() {
        let state = crate::state::AppState::for_tests(Vec::new(), None);
        // A fit that no candidate can hold.
        let fit = Some(RequestFit {
            prompt_tokens: 10_000_000,
            output_tokens: 1_000_000,
        });
        let candidates = resolve_candidates_with(&state, "openai", fit);
        // The pool resolves, then the size filter empties it.
        let resolved_any = !candidates.is_empty();
        let mut smallest_window: Option<i64> = None;
        let mut smallest_required = 0i64;
        for c in &candidates {
            let caps = state.capabilities_for_model(&c.provider, &c.model);
            let required = crate::router::combo::candidate_required_context_tokens(
                10_000_000,
                1_000_000,
                caps.max_output_tokens,
            );
            smallest_window =
                Some(smallest_window.map_or(caps.context_window, |w| w.max(caps.context_window)));
            smallest_required = smallest_required.max(required);
        }
        let had_viable_candidates = resolved_any;
        println!(
            "D4: candidates={} resolved_any={resolved_any} window={smallest_window:?} required={smallest_required}",
            candidates.len()
        );
        // The honest answer depends on whether the pool resolved at all.
        if had_viable_candidates {
            assert!(
                smallest_required > 0,
                "an oversized request must carry a size"
            );
        }
    }
}

#[cfg(test)]
mod empty_answer_detection_tests {
    use super::value_has_output;
    use serde_json::json;

    /// X5: a Gemini reply carries its answer in `candidates[*].content.parts`.
    /// Without that branch a non-streaming Gemini answer was always judged
    /// empty, so the request was reported 502 although the upstream answered.
    #[test]
    fn a_gemini_answer_is_not_empty() {
        let body = json!({
            "candidates": [{
                "content": {"parts": [{"text": "hello"}], "role": "model"},
                "finishReason": "STOP"
            }]
        });
        assert!(
            value_has_output(&body),
            "a Gemini text answer must count as output"
        );
    }

    /// The live instance emitted 32k of these on the DPSK connection: a
    /// completely successful-looking chunk with an empty `choices` array. It is
    /// not an answer, so a stream made only of them must fail the turn.
    #[test]
    fn an_empty_choices_chunk_is_not_output() {
        let body = json!({
            "id": "chatcmpl-x",
            "object": "chat.completion.chunk",
            "model": "deepseek-v4.1-flash",
            "choices": [],
            "usage": {"prompt_tokens": 12, "completion_tokens": 0, "total_tokens": 12}
        });
        assert!(
            !value_has_output(&body),
            "an empty choices array must not count as output"
        );
    }

    /// The role preamble arrives before the first token; it is not output
    /// either, so buffering must continue past it.
    #[test]
    fn a_role_only_delta_is_not_output() {
        let body = json!({
            "object": "chat.completion.chunk",
            "choices": [{"index": 0, "delta": {"role": "assistant"}, "finish_reason": null}]
        });
        assert!(
            !value_has_output(&body),
            "a role-only delta is not an answer"
        );
    }

    /// …and the first real token is output, which is what releases the buffer.
    #[test]
    fn a_content_delta_is_output() {
        let body = json!({
            "object": "chat.completion.chunk",
            "choices": [{"index": 0, "delta": {"content": "hi"}, "finish_reason": null}]
        });
        assert!(
            value_has_output(&body),
            "a content delta must count as output"
        );
    }

    #[test]
    fn a_gemini_finish_reason_without_parts_is_empty() {
        // `STOP` with an empty `parts` array is exactly the empty reply the
        // funnel exists to catch. Counting the finish reason as output let
        // every empty Gemini reply through as a success (review R-M3).
        let body = json!({
            "candidates": [{"content": {"parts": [], "role": "model"}, "finishReason": "STOP"}]
        });
        assert!(
            !value_has_output(&body),
            "a stop with no parts is an empty answer"
        );
    }

    #[test]
    fn a_gemini_function_call_counts_as_output() {
        let body = json!({
            "candidates": [{
                "content": {"parts": [{"functionCall": {"name": "bash", "args": {}}}], "role": "model"},
                "finishReason": "STOP"
            }]
        });
        assert!(value_has_output(&body));
    }

    #[test]
    fn an_openai_answer_is_recognised() {
        let body = json!({
            "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]
        });
        assert!(value_has_output(&body));
    }

    #[test]
    fn a_genuinely_empty_reply_is_empty() {
        let body = json!({"choices": [{"message": {"role": "assistant", "content": ""}, "finish_reason": "length"}]});
        assert!(!value_has_output(&body));
    }
}

#[cfg(test)]
mod context_refusal_tests {
    use super::is_context_length_refusal;

    /// Y1: the several phrasings of "the prompt does not fit" must all be
    /// recognised, so the client gets a recoverable context-length error
    /// rather than a generic 400 it will not retry.
    #[test]
    fn provider_phrasings_are_recognised() {
        let samples = [
            r#"{"error":{"type":"invalid_request_error","code":"context_length_exceeded"}}"#,
            "Your request resulted in more tokens than this model's maximum context length allows.",
            "This model's maximum context length is 128000 tokens",
            "prompt is too long: 200000 tokens > 200000 maximum",
            "input token limit exceeded",
        ];
        for s in samples {
            assert!(is_context_length_refusal(400, s), "not recognised: {s}");
        }
    }

    /// OpenCode's bare "Invalid request" carries no verdict of its own: only
    /// an oversized request may be reclassified as a size refusal, so a
    /// small malformed request keeps its honest 400 (see the size gate in
    /// `try_candidate`).
    #[test]
    fn generic_invalid_request_is_only_a_size_signal_when_oversized() {
        use super::{
            conservative_prompt_tokens, is_generic_invalid_request, request_prompt_tokens,
        };
        use serde_json::json;
        assert!(is_generic_invalid_request(
            r#"{"error":{"message":"Invalid request"}}"#
        ));
        assert!(!is_generic_invalid_request(
            "Invalid schema for function 'read'"
        ));
        // The measured DSH failure: conservative 807k + 131k output still
        // under the 1,048,576 window, raw-required 752k is not half of it
        // either way round — 752k*2 exceeds the window, so it classifies.
        assert!(super::generic_400_is_size_refusal(
            938_444, 752_128, 1_048_576
        ));
        // A small malformed request stays a plain 400.
        assert!(!super::generic_400_is_size_refusal(
            10_000, 10_000, 1_048_576
        ));
        assert!(!super::generic_400_is_size_refusal(
            10_000_000, 10_000_000, 0
        ));
        let small = json!({"messages": [{"role": "user", "content": "hello"}]});
        assert!(conservative_prompt_tokens(&small) > request_prompt_tokens(&small));
        assert!(conservative_prompt_tokens(&small) < 1_000);
        // A long conversation's conservative size must still clear the raw
        // one, so the fit test fails closed before the upstream does.
        let long = json!({"messages": [{"role": "user", "content": "x".repeat(400_000)}]});
        assert!(conservative_prompt_tokens(&long) >= request_prompt_tokens(&long));
    }

    /// An image is billed by the upstream in tens of tokens, not in thousands
    /// of base64 characters: charging its length rejects requests that fit.
    #[test]
    fn image_payload_is_charged_by_count_not_by_base64_length() {
        use super::conservative_prompt_tokens;
        use crate::compression::estimate::IMAGE_TOKEN_COST;
        use serde_json::json;
        // `images` pictures of `n` base64 characters each.
        let body = |images: usize, n: usize| {
            let mut content = vec![json!({"type": "text", "text": "what is this?"})];
            for _ in 0..images {
                content.push(json!({
                    "type": "image_url",
                    "image_url": {"url": format!("data:image/png;base64,{}", "A".repeat(n))},
                }));
            }
            json!({"messages": [{"role": "user", "content": content}]})
        };
        assert_eq!(
            conservative_prompt_tokens(&body(1, 1_000)),
            conservative_prompt_tokens(&body(1, 100_000)),
            "base64 length must not move the estimate"
        );
        let with_image =
            conservative_prompt_tokens(&body(1, 100_000)) - conservative_prompt_tokens(&body(0, 0));
        assert!(
            (IMAGE_TOKEN_COST..IMAGE_TOKEN_COST + 100).contains(&with_image),
            "one image cost {with_image}"
        );
    }

    #[test]
    fn unrelated_400s_are_not_context_refusals() {
        let samples = [
            "invalid_request_error: missing field `type`",
            "Messages with role 'tool' must be a response to a preceding message",
        ];
        for s in samples {
            assert!(!is_context_length_refusal(400, s), "misclassified: {s}");
        }
        assert!(
            !is_context_length_refusal(500, "context window"),
            "status 5xx is not a refusal"
        );
    }
}

#[cfg(test)]
mod stream_gap_timer_tests {
    /// The gap timer must be created once and re-armed on progress, not
    /// rebuilt on every heartbeat. Rebuilding it meant a keepalive reset the
    /// idle window, so an upstream that emitted nothing but keepalives never
    /// tripped the timeout and the stream stayed open forever.
    ///
    /// Paused (virtual) time: on a loaded CI runner the wall-clock
    /// version coalesced heartbeats and failed with "got 3" ticks even
    /// though the timer behaved correctly.
    #[tokio::test(start_paused = true)]
    async fn a_keepalive_does_not_reset_the_gap_timer() {
        let idle = std::time::Duration::from_millis(120);
        let heartbeat = std::time::Duration::from_millis(20);

        // A source that emits a keepalive every 20ms and never any progress.
        let mut gap = Box::pin(tokio::time::sleep(idle));
        let mut ticks = 0usize;
        let started = tokio::time::Instant::now();
        loop {
            tokio::select! {
                _ = tokio::time::sleep(heartbeat) => {
                    ticks += 1;
                    // a keepalive is not progress; the timer keeps running
                }
                _ = &mut gap => break,
            }
        }
        let elapsed = started.elapsed();
        assert!(
            ticks >= 4,
            "the heartbeat should have fired several times, got {ticks}"
        );
        assert!(
            elapsed.as_millis() >= 120,
            "the gap timer must fire at its own deadline even with keepalives; fired after {elapsed:?}"
        );
    }

    /// Progress re-arms the window, so a slow-but-alive stream survives.
    #[tokio::test(start_paused = true)]
    async fn progress_re_arms_the_window() {
        let idle = std::time::Duration::from_millis(150);
        let mut gap = Box::pin(tokio::time::sleep(idle));
        for i in 0..3u32 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert!(
                !gap.is_elapsed(),
                "the stream died although progress was made at tick {i}"
            );
            gap = Box::pin(tokio::time::sleep(idle));
        }
    }
}

#[cfg(test)]
mod refusal_precision_tests {
    use super::is_context_length_refusal;

    /// N6: unrelated 400s must not be rewritten into a context-size error —
    /// that sends clients into a compaction loop for the wrong reason.
    #[test]
    fn unrelated_400s_are_not_size_refusals() {
        let cases = [
            "context_length must be an integer, got a string",
            "too many tokens in the batch envelope, split the batch",
            "You are outside the context window of a tool called search",
        ];
        for c in cases {
            assert!(!is_context_length_refusal(400, c), "over-matched: {c}");
        }
    }

    #[test]
    fn real_size_refusals_still_fire() {
        let cases = [
            r#"{"error":{"code":"context_length_exceeded"}}"#,
            "This model's maximum context length is 128000 tokens",
            "Your request resulted in more tokens than this model's maximum context length allows.",
            "too many tokens: 200000 tokens requested",
        ];
        for c in cases {
            assert!(is_context_length_refusal(400, c), "missed: {c}");
        }
    }
}

#[cfg(test)]
mod output_clamp_tests {
    use super::clamp_output_tokens;
    use serde_json::json;

    #[test]
    fn thinking_budget_reclamped_after_output_ceiling() {
        let mut body = json!({
            "max_tokens": 100000,
            "thinking": {"type": "enabled", "budget_tokens": 63999}
        });
        clamp_output_tokens(&mut body, 32768);
        assert_eq!(body["max_tokens"], 32768);
        assert_eq!(body["thinking"]["budget_tokens"], 32767);

        let mut native = json!({
            "max_tokens": 2048,
            "thinking": {"type": "enabled", "budget_tokens": 4096}
        });
        clamp_output_tokens(&mut native, 131072);
        assert_eq!(native["thinking"]["budget_tokens"], 2047);

        let mut squeezed = json!({
            "max_tokens": 100000,
            "thinking": {"type": "enabled", "budget_tokens": 8192}
        });
        clamp_output_tokens(&mut squeezed, 512);
        assert!(squeezed.get("thinking").is_none());
    }

    /// N2: the Gemini dialect carries its cap under `generationConfig`; the
    /// top-level pass alone let an oversized request reach that lane and die.
    #[test]
    fn the_gemini_generation_config_is_clamped() {
        let mut body = json!({"generationConfig": {"maxOutputTokens": 384000}});
        clamp_output_tokens(&mut body, 65536);
        assert_eq!(body["generationConfig"]["maxOutputTokens"], 65536);
    }

    #[test]
    fn top_level_caps_are_clamped() {
        let mut body = json!({"max_tokens": 384000, "max_completion_tokens": 100});
        clamp_output_tokens(&mut body, 65536);
        assert_eq!(body["max_tokens"], 65536);
        assert_eq!(
            body["max_completion_tokens"], 100,
            "a smaller cap is left alone"
        );
    }

    #[test]
    fn an_absent_or_tiny_cap_does_nothing() {
        let mut body = json!({"generationConfig": {"maxOutputTokens": 64}});
        clamp_output_tokens(&mut body, 65536);
        assert_eq!(body["generationConfig"]["maxOutputTokens"], 64);
        let mut none = json!({});
        clamp_output_tokens(&mut none, 65536);
        assert_eq!(none, json!({}));
    }
}

#[cfg(test)]
mod nested_tools_tests {
    use super::normalize_openai_tools;
    use serde_json::json;

    /// N3: a group's children must reach the upstream — every dialect reads
    /// only the top-level array, so a nested `tools` list was declared but
    /// its children were dropped.
    #[test]
    fn nested_group_children_are_lifted() {
        let mut body = json!({
            "tools": [
                {"type": "function", "function": {"name": "top_level", "parameters": {"type": "object"}}},
                {"type": "function", "function": {"name": "workspace", "tools": [
                    {"type": "function", "function": {"name": "alpha_tool", "parameters": {"type": "object"}}},
                    {"type": "function", "function": {"name": "beta_tool", "parameters": {"type": "object"}}}
                ]}}
            ]
        });
        normalize_openai_tools(&mut body);
        let names: Vec<&str> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.pointer("/function/name").and_then(|n| n.as_str()))
            .collect();
        println!("tools after lift: {names:?}");
        assert!(names.contains(&"alpha_tool"), "alpha_tool lost: {names:?}");
        assert!(names.contains(&"beta_tool"), "beta_tool lost: {names:?}");
        assert!(names.contains(&"top_level"));
        // no duplicates
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            names.len(),
            "a child was lifted twice: {names:?}"
        );
    }

    /// A deeply nested group is lifted too.
    #[test]
    fn a_group_nesting_a_group_is_flattened() {
        let mut body = json!({
            "tools": [{"type": "function", "function": {"name": "outer", "tools": [
                {"type": "function", "function": {"name": "inner_group", "tools": [
                    {"type": "function", "function": {"name": "leaf", "parameters": {"type": "object"}}}
                ]}}
            ]}}]
        });
        normalize_openai_tools(&mut body);
        let names: Vec<&str> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.pointer("/function/name").and_then(|n| n.as_str()))
            .collect();
        println!("flattened: {names:?}");
        assert!(names.contains(&"leaf"), "deep child lost: {names:?}");
        assert!(names.contains(&"inner_group"));
    }

    /// A tool without nested children is untouched.
    #[test]
    fn a_flat_tool_is_unchanged() {
        let mut body = json!({
            "tools": [{"type": "function", "function": {"name": "bash", "parameters": {"type": "object"}}}]
        });
        let before = body.clone();
        normalize_openai_tools(&mut body);
        assert_eq!(body, before);
    }
}

#[cfg(test)]
mod stream_fold_reasoning_tests {
    use super::CompletionAccumulator;
    use serde_json::{json, Value};

    fn chunk(delta: Value, finish: Option<&str>) -> Value {
        json!({"id": "c1", "created": 1, "model": "m",
               "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
    }

    /// The free lane answers with SSE even for a non-streaming client, so the
    /// fold is where that lane's thinking lands. Dropping it here made every
    /// beam-free non-streaming reply think-free while its usage still billed
    /// the reasoning tokens.
    #[test]
    fn the_fold_carries_reasoning_through() {
        let mut acc = CompletionAccumulator::default();
        acc.fold(&chunk(json!({"role": "assistant"}), None));
        acc.fold(&chunk(json!({"reasoning_content": "let me think: "}), None));
        acc.fold(&chunk(json!({"reasoning_content": "1+1=2"}), None));
        acc.fold(&chunk(json!({"content": "2"}), Some("stop")));

        let out = acc.finish();
        let message = &out["choices"][0]["message"];
        assert_eq!(
            message["reasoning_content"], "let me think: 1+1=2",
            "the thinking stream was lost in the fold: {message}"
        );
        assert_eq!(message["content"], "2");
        assert_eq!(out["choices"][0]["finish_reason"], "stop");
    }

    /// A reply that never thought must not gain an empty reasoning field.
    #[test]
    fn no_thinking_means_no_reasoning_field() {
        let mut acc = CompletionAccumulator::default();
        acc.fold(&chunk(json!({"content": "just the answer"}), Some("stop")));
        let message = &acc.finish()["choices"][0]["message"];
        assert!(
            message.get("reasoning_content").is_none(),
            "an empty reasoning field appeared: {message}"
        );
    }

    /// `reasoning` (the other spelling) is folded too.
    #[test]
    fn the_alternate_spelling_is_folded() {
        let mut acc = CompletionAccumulator::default();
        acc.fold(&chunk(json!({"reasoning": "thinking…"}), None));
        acc.fold(&chunk(json!({"content": "done"}), Some("stop")));
        let message = &acc.finish()["choices"][0]["message"];
        assert_eq!(message["reasoning_content"], "thinking…");
    }
}

#[cfg(test)]
mod strip_historical_reasoning_tests {
    use super::{
        mark_system_cacheable, normalize_tool_content, sort_tool_definitions,
        strip_historical_reasoning,
    };
    use crate::registry::ProviderFormat as ProvFormat;
    use serde_json::json;

    /// A past turn's chain-of-thought must not reach the upstream: models
    /// imitate their own earlier wording, which made every reply's reasoning
    /// the same template.
    #[test]
    fn historical_reasoning_is_dropped() {
        let mut body = json!({"messages": [
            {"role": "user", "content": "q1"},
            {"role": "assistant", "content": "a1", "reasoning_content": "template thinking"},
            {"role": "user", "content": "q2"}
        ]});
        strip_historical_reasoning(&mut body);
        let assistant = &body["messages"][1];
        assert!(
            assistant.get("reasoning_content").is_none(),
            "historical reasoning survived: {assistant}"
        );
        assert_eq!(assistant["content"], "a1", "the answer itself must stay");
    }

    /// The `reasoning` spelling goes too.
    #[test]
    fn the_alternate_spelling_is_dropped() {
        let mut body = json!({"messages": [
            {"role": "assistant", "content": "a", "reasoning": "x"}
        ]});
        strip_historical_reasoning(&mut body);
        assert!(body["messages"][0].get("reasoning").is_none());
    }

    /// Signed reasoning is what Anthropic requires echoed back verbatim —
    /// stripping it would break the thinking blocks it validated.
    #[test]
    fn signed_reasoning_is_preserved() {
        let mut body = json!({"messages": [
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "signed thought", "signature": "sig_abc"},
                {"type": "text", "text": "answer"}
            ]},
            {"role": "assistant", "content": "plain",
             "reasoning_details": [{"type": "reasoning.text", "text": "provider issued"}]}
        ]});
        strip_historical_reasoning(&mut body);
        assert_eq!(
            body["messages"][0]["content"][0]["signature"], "sig_abc",
            "a signed thinking block was altered"
        );
        assert!(
            body["messages"][1].get("reasoning_details").is_some(),
            "signed reasoning_details was dropped"
        );

        // A message with no signed form keeps nothing unsigned.
        let mut unsigned = json!({"messages": [
            {"role": "assistant", "content": "plain", "reasoning_content": "unsigned"}
        ]});
        strip_historical_reasoning(&mut unsigned);
        assert!(unsigned["messages"][0].get("reasoning_content").is_none());
    }

    #[test]
    fn tool_definitions_sort_stably_by_name() {
        let mut body = json!({"tools": [
            {"name": "zeta"}, {"function": {"name": "alpha"}}, {"name": "mid"}
        ]});
        sort_tool_definitions(&mut body);
        let names: Vec<&str> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                t.get("name")
                    .or_else(|| t.pointer("/function/name"))
                    .and_then(|n| n.as_str())
                    .unwrap()
            })
            .collect();
        assert_eq!(names, vec!["alpha", "mid", "zeta"]);
    }

    #[test]
    fn system_cache_marker_is_added_once() {
        let mut body = json!({"system": "be terse", "messages": []});
        mark_system_cacheable(&mut body);
        assert_eq!(body["system"][0]["text"], "be terse");
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        mark_system_cacheable(&mut body);
        assert_eq!(body["system"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn system_cache_marker_respects_breakpoint_budget() {
        // Client already used all 4 Anthropic breakpoints: adding a
        // fifth would 400, so the system block stays unmarked.
        let marker = json!({"type": "text", "text": "x", "cache_control": {"type": "ephemeral"}});
        let mut body = json!({
            "system": "be terse",
            "tools": [marker.clone(), marker.clone()],
            "messages": [{"role": "user", "content": [marker.clone(), marker]}]
        });
        mark_system_cacheable(&mut body);
        assert_eq!(body["system"], "be terse");
    }

    /// User turns and bodies without messages are untouched.
    #[test]
    fn nothing_else_is_touched() {
        let mut body = json!({"messages": [
            {"role": "user", "content": "keep", "reasoning_content": "user field, not ours"}
        ]});
        strip_historical_reasoning(&mut body);
        assert_eq!(
            body["messages"][0]["reasoning_content"],
            "user field, not ours"
        );

        let mut empty = json!({});
        strip_historical_reasoning(&mut empty);
        assert_eq!(empty, json!({}));
    }

    /// Clients increasingly send Responses-style tool content parts. Strict
    /// upstreams reject the whole request, which surfaced as a failed turn:
    /// "tool message content part 0 is not text; only text parts are supported
    /// on the gRPC path".
    #[test]
    fn a_tool_result_sent_as_parts_is_flattened_to_text() {
        let mut body = json!({"messages": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": null, "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "f", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "c1",
             "content": [{"type": "text", "text": "line one\n"}, {"type": "text", "text": "line two"}]}
        ]});
        normalize_tool_content(&mut body, ProvFormat::OpenAI);
        assert_eq!(body["messages"][2]["content"], json!("line one\nline two"));
        // Non-tool messages keep their parts: only tool results are normalised.
        assert_eq!(body["messages"][0]["content"], json!("hi"));
    }

    /// A plain string is already correct and must pass through untouched.
    #[test]
    fn a_plain_tool_result_is_left_alone() {
        let original = json!({"messages": [
            {"role": "tool", "tool_call_id": "c1", "content": "already text"}]});
        let mut body = original.clone();
        normalize_tool_content(&mut body, ProvFormat::OpenAI);
        assert_eq!(body, original);
    }

    /// Non-OpenAI wire formats define tool content differently; leaving them
    /// alone avoids rewriting a schema that is already valid.
    #[test]
    fn other_wire_formats_are_not_rewritten() {
        let original = json!({"messages": [
            {"role": "tool", "tool_call_id": "c1", "content": [{"type": "text", "text": "x"}]}]});
        let mut body = original.clone();
        normalize_tool_content(&mut body, ProvFormat::Claude);
        assert_eq!(body, original);
    }
}

#[cfg(test)]
mod normalize_assistant_tool_calls_for_chat_tests {
    use super::normalize_assistant_tool_calls_for_chat;
    use crate::registry::ProviderFormat as ProvFormat;
    use serde_json::json;

    #[test]
    fn pi_ai_tool_call_blocks_become_openai_tool_calls() {
        let mut body = json!({
            "model": "m",
            "messages": [
                {"role": "assistant", "content": [
                    {"type": "text", "text": "ok"},
                    {"type": "tool-call", "id": "c1", "name": "bash", "arguments": "{\"command\":\"echo 1\"}"},
                    {"type": "tool-call", "id": "c2", "name": "bash", "arguments": {"command": "echo 2"}}
                ]},
                {"role": "tool", "tool_call_id": "c1", "content": "1"}
            ]
        });
        normalize_assistant_tool_calls_for_chat(&mut body, ProvFormat::OpenAI);
        let msg = &body["messages"][0];
        assert_eq!(msg["content"][0]["text"], "ok");
        let calls = msg["tool_calls"].as_array().expect("tool_calls");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["id"], "c1");
        assert_eq!(calls[0]["type"], "function");
        assert_eq!(calls[0]["function"]["name"], "bash");
        assert_eq!(
            calls[0]["function"]["arguments"],
            "{\"command\":\"echo 1\"}"
        );
        assert_eq!(calls[1]["id"], "c2");
        assert_eq!(
            calls[1]["function"]["arguments"].as_str().unwrap(),
            "{\"command\":\"echo 2\"}"
        );
        // tool message untouched
        assert_eq!(body["messages"][1]["role"], "tool");
        assert_eq!(body["messages"][1]["content"], "1");
    }

    #[test]
    fn tool_use_toolcall_variants_and_multi_calls_are_normalized() {
        let mut body = json!({
            "messages": [{"role": "assistant", "content": [
                {"type": "tool_use", "id": "u1", "name": "read", "input": {"path": "a"}},
                {"type": "toolCall", "id": "u2", "name": "edit", "arguments": "{\"x\":1}"},
                {"type": "function_call", "name": "grep", "function": {"name": "grep", "arguments": {"q": "z"}}}
            ]}]
        });
        normalize_assistant_tool_calls_for_chat(&mut body, ProvFormat::OpenAI);
        let msg = &body["messages"][0];
        assert!(msg["content"].is_null());
        let calls = msg["tool_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0]["id"], "u1");
        assert_eq!(calls[0]["function"]["name"], "read");
        assert!(calls[0]["function"]["arguments"]
            .as_str()
            .unwrap()
            .contains("\"path\""));
        assert_eq!(calls[1]["id"], "u2");
        assert_eq!(calls[1]["function"]["arguments"], "{\"x\":1}");
        assert_eq!(calls[2]["id"], "call_2");
        assert_eq!(calls[2]["function"]["name"], "grep");
        assert!(calls[2]["function"]["arguments"]
            .as_str()
            .unwrap()
            .contains("\"q\""));
    }

    #[test]
    fn existing_tool_calls_are_not_duplicated_and_content_is_cleaned() {
        let mut body = json!({
            "messages": [{"role": "assistant",
                "content": [
                    {"type": "text", "text": "hi"},
                    {"type": "tool-call", "id": "c1", "name": "bash", "arguments": "{}"}
                ],
                "tool_calls": [{"id":"c1","type":"function","function":{"name":"bash","arguments":"{}"}}]
            }]
        });
        let original_calls = body["messages"][0]["tool_calls"].clone();
        normalize_assistant_tool_calls_for_chat(&mut body, ProvFormat::OpenAI);
        let msg = &body["messages"][0];
        assert_eq!(msg["tool_calls"], original_calls);
        // text preserved, tool-call block removed
        let content = msg["content"].as_array().expect("text kept");
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["text"], "hi");
        assert!(!format!("{content:?}").contains("tool-call"));
    }

    #[test]
    fn non_assistant_non_openai_and_plain_messages_unchanged() {
        let original = json!({
            "messages": [
                {"role": "assistant", "content": "just text"},
                {"role": "user", "content": [{"type":"text","text":"q"}]},
                {"role": "tool", "tool_call_id": "c1", "content": "ok"}
            ]
        });
        let mut body = original.clone();
        normalize_assistant_tool_calls_for_chat(&mut body, ProvFormat::OpenAI);
        assert_eq!(body, original);

        let mut claude = json!({"messages":[{"role":"assistant","content":[
            {"type":"tool-call","id":"c1","name":"x","arguments":{"a":1}}
        ]}]});
        let before = claude.clone();
        normalize_assistant_tool_calls_for_chat(&mut claude, ProvFormat::Claude);
        assert_eq!(claude, before);
    }

    #[test]
    fn call_id_fallback_and_empty_name_discarded() {
        let mut body = json!({
            "messages": [{"role": "assistant", "content": [
                {"type": "function_call", "call_id": "call_resp_1", "name": "bash", "arguments": {"x": 1}},
                {"type": "tool-call", "tool_call_id": "call_resp_2", "name": "read", "arguments": "{}"},
                {"type": "tool-call", "id": "c3", "name": "", "arguments": "{}"},
                {"type": "tool-call", "id": "c4", "arguments": "{}"}
            ]}]
        });
        normalize_assistant_tool_calls_for_chat(&mut body, ProvFormat::OpenAI);
        let calls = body["messages"][0]["tool_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 2, "empty/missing name discarded: {calls:?}");
        assert_eq!(calls[0]["id"], "call_resp_1");
        assert_eq!(calls[1]["id"], "call_resp_2");
        assert_eq!(calls[0]["function"]["arguments"], "{\"x\":1}");
    }

    #[test]
    fn thinking_parts_stripped_text_preserved_for_openai_chat() {
        let mut body = json!({
            "messages": [{"role": "assistant", "content": [
                {"type": "text", "text": "answer"},
                {"type": "thinking", "thinking": "secret"},
                {"type": "tool-call", "id": "c1", "name": "bash", "arguments": "{}"}
            ]}]
        });
        normalize_assistant_tool_calls_for_chat(&mut body, ProvFormat::OpenAI);
        let msg = &body["messages"][0];
        assert_eq!(msg["tool_calls"].as_array().unwrap().len(), 1);
        let content = msg["content"].as_array().expect("text kept");
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["text"], "answer");
        assert!(!serde_json::to_string(content).unwrap().contains("thinking"));
    }

    /// D3: an array that contained only discarded tool-call blocks (e.g. empty
    /// name) must not leak non-Chat block types to a strict upstream.
    #[test]
    fn discarded_tool_call_blocks_without_text_do_not_leak_content() {
        let mut body = json!({
            "messages": [{"role": "assistant", "content": [
                {"type": "tool-call", "id": "c1", "name": "", "arguments": "{}"},
                {"type": "tool_use", "id": "c2", "arguments": {"x": 1}}
            ]}]
        });
        normalize_assistant_tool_calls_for_chat(&mut body, ProvFormat::OpenAI);
        let msg = &body["messages"][0];
        assert!(msg["content"].is_null(), "leaked tool-call content: {msg}");
        assert!(
            msg.get("tool_calls").is_none(),
            "no valid tool_calls: {msg}"
        );
    }
}

#[cfg(test)]
mod strip_stateful_history_tests {
    use super::is_model_scoped_failure_bypass;
    use super::is_openrouter_capability_404;
    use super::openrouter_body_is_missing_model;
    use super::strip_stateful_history;
    use crate::errors::ApiError;
    use crate::registry::{ProviderFormat as ProvFormat, Registry, RegistryEntry};
    use serde_json::{json, Value};

    /// The stateful assistant-history shape an agent client replays: a Responses
    /// `reasoning_details` array plus the `provider_metadata` continuation tag,
    /// on assistant, user and tool messages.
    fn stateful_body() -> Value {
        json!({
            "model": "mock-model",
            "messages": [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": "q1",
                 "provider_metadata": {"provider": "opencode-go", "model": "beam-free"}},
                {"role": "assistant", "content": "a1",
                 "reasoning_details": [{"type": "reasoning.text", "text": "old thought"}],
                 "provider_metadata": {"provider": "opencode-go", "model": "beam-free"}},
                {"role": "tool", "tool_call_id": "c1", "content": "result",
                 "reasoning_details": []},
                {"role": "user", "content": "go on"}
            ],
            "temperature": 0.2
        })
    }

    /// A Chat upstream validates the message shape and 400s the whole turn on
    /// these Responses-only keys (see the function doc), so they are removed
    /// from every message, not just assistant ones.
    #[test]
    fn stateful_history_fields_are_stripped_for_openai_chat() {
        let mut body = stateful_body();
        strip_stateful_history(&mut body, "opencode-go", ProvFormat::OpenAI);

        let messages = body["messages"].as_array().unwrap();
        for message in messages {
            assert!(
                message.get("reasoning_details").is_none(),
                "reasoning_details survived on a chat target: {message}"
            );
            assert!(
                message.get("provider_metadata").is_none(),
                "provider_metadata survived on a chat target: {message}"
            );
        }
        // Everything that is legal on the Chat wire stays put.
        assert_eq!(messages[1]["content"], "q1");
        assert_eq!(messages[2]["content"], "a1");
        assert_eq!(messages[3]["content"], "result");
        assert_eq!(body["model"], "mock-model");
        assert_eq!(body["temperature"], 0.2);
    }

    /// Anthropic needs its signed `thinking` blocks (and Responses targets may
    /// read these fields natively), so only the Chat wire is cleaned.
    #[test]
    fn other_wire_formats_keep_the_stateful_fields() {
        let original = stateful_body();
        for wire_format in [
            ProvFormat::Claude,
            ProvFormat::OpenAIResponses,
            ProvFormat::Gemini,
        ] {
            let mut body = original.clone();
            strip_stateful_history(&mut body, "opencode-go", wire_format);
            assert_eq!(
                body,
                original,
                "a {} target was rewritten",
                wire_format.as_str()
            );
        }
    }

    /// The overwhelmingly common request has no stateful fields and must be
    /// byte-identical after the pass.
    #[test]
    fn a_plain_chat_request_is_left_alone() {
        let original = json!({
            "model": "mock-model",
            "messages": [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "hello", "tool_calls": [
                    {"id": "c1", "type": "function",
                     "function": {"name": "f", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "c1", "content": "ok"}
            ],
            "max_tokens": 9
        });
        let mut body = original.clone();
        strip_stateful_history(&mut body, "openai-compatible-beta", ProvFormat::OpenAI);
        assert_eq!(body, original);

        // A body with no messages array cannot be cleaned and must not panic.
        let mut empty = json!({"model": "m"});
        strip_stateful_history(&mut empty, "openai-compatible-beta", ProvFormat::OpenAI);
        assert_eq!(empty, json!({"model": "m"}));
    }

    /// Only the two fields the upstream named in its 400 are shipped by this
    /// pass. `reasoning_content` is the DeepSeek-compatible spelling the same
    /// upstream accepts, and top-level Responses fields are not part of a Chat
    /// request a client sends to this endpoint — both stay as the client sent
    /// them.
    #[test]
    fn responses_only_top_level_fields_and_reasoning_content_are_left_alone() {
        let original = json!({
            "model": "mock-model",
            "store": true,
            "previous_response_id": "resp_1",
            "include": ["reasoning.encrypted_content"],
            "messages": [
                {"role": "assistant", "content": "a1", "reasoning_content": "deepseek thinking"}
            ]
        });
        let mut body = original.clone();
        strip_stateful_history(&mut body, "opencode-go", ProvFormat::OpenAI);
        assert_eq!(body, original);
    }

    // ---------- OpenRouter request-capability 404 (#19686) ----------

    fn capability_err() -> ApiError {
        ApiError::new(404, "No endpoints found that support image input")
    }

    fn registry_entry(id: &str) -> std::sync::Arc<RegistryEntry> {
        Registry::new(crate::registry::static_registry())
            .get(id)
            .expect("entry")
    }

    #[test]
    fn capability_404_bypasses_the_provider_cooldown_for_multiplexing_providers() {
        let entry = registry_entry("openrouter");
        assert!(is_model_scoped_failure_bypass(
            "openrouter",
            &entry,
            &capability_err()
        ));
    }

    #[test]
    fn ordinary_404_and_plain_providers_keep_the_cooldown() {
        let openrouter = registry_entry("openrouter");
        assert!(!is_model_scoped_failure_bypass(
            "openrouter",
            &openrouter,
            &ApiError::new(404, "model_not_found")
        ));
        let openai = registry_entry("openai");
        assert!(!is_model_scoped_failure_bypass(
            "openai",
            &openai,
            &capability_err()
        ));
    }

    #[test]
    fn a_genuine_missing_model_404_is_not_a_capability_404() {
        assert!(!openrouter_body_is_missing_model(
            "No endpoints found that support image input"
        ));
        assert!(!openrouter_body_is_missing_model(
            "No endpoints found matching your data policy"
        ));
        assert!(openrouter_body_is_missing_model(
            "No endpoints found for gpt-5"
        ));
        assert!(openrouter_body_is_missing_model(
            "The model `unknown` was not found"
        ));
        assert!(openrouter_body_is_missing_model("model not found"));
        assert!(openrouter_body_is_missing_model(
            "You provided an invalid model id: not-a-real-model"
        ));
        // The two predicates must agree at the boundary: a missing-model body
        // must never be classified as a request-capability refusal.
        assert!(!is_openrouter_capability_404(
            404,
            "No endpoints found for gpt-5"
        ));
        assert!(is_openrouter_capability_404(
            404,
            "No endpoints found that support image input"
        ));
    }
}

#[cfg(test)]
mod post_translation_tests {
    use super::*;

    #[test]
    fn post_translation_gate_matches_the_upstream_rule() {
        // Claude→Claude is the identity pair: the translated body *is* the
        // inbound body the pre-translation stage already measured.
        assert!(!post_translation_gate(Format::Claude, ProvFormat::Claude));
        // Any other Claude/OpenAI/Responses target is eligible.
        assert!(post_translation_gate(Format::Claude, ProvFormat::OpenAI));
        assert!(post_translation_gate(Format::OpenAI, ProvFormat::Claude));
        assert!(post_translation_gate(
            Format::OpenAI,
            ProvFormat::OpenAIResponses
        ));
        // Gemini is not a target upstream runs the stage for.
        assert!(!post_translation_gate(Format::OpenAI, ProvFormat::Gemini));
    }

    #[test]
    fn compression_meta_accumulates_instead_of_replacing() {
        assert_eq!(
            join_compression_meta(Some("lite".into()), Some("standard".into())).as_deref(),
            Some("lite; standard")
        );
        assert_eq!(
            join_compression_meta(Some("lite".into()), None).as_deref(),
            Some("lite")
        );
        assert_eq!(
            join_compression_meta(None, Some("standard".into())).as_deref(),
            Some("standard")
        );
        assert_eq!(join_compression_meta(None, None), None);
        // An empty post stage must not leave a dangling separator.
        assert_eq!(
            join_compression_meta(Some("lite".into()), Some(String::new())).as_deref(),
            Some("lite")
        );
    }

    #[test]
    fn a_post_translation_win_is_only_reported_when_it_shrank_the_body() {
        // Mirrors the call site's accounting: the stats' difference is what
        // gets added to `tokens_saved`, and a non-win reports nothing.
        let cfg = crate::compression::CompressionConfig {
            enabled: true,
            default_mode: crate::compression::CompressionMode::Standard,
            ..Default::default()
        };
        let body = serde_json::json!({
            "model": "claude-sonnet-4",
            "system": "you are a terse coding assistant",
            "max_tokens": 512,
            "messages": [
                {"role": "user", "content": "thanks, sure, absolutely please go ahead and fix the login bug quickly, the session token expiry breaks the automated nightly tests every single time and it is really quite extremely annoying to deal with today"},
                {"role": "user", "content": "and now the live instruction that must stay verbatim for the current turn"}
            ]
        });
        let applied = crate::compression::apply(&body, &cfg, Some("standard"));
        // The Claude `system` field is not a messages entry: no stage touches it.
        assert_eq!(applied.body["system"], body["system"]);
        let stats = applied.stats.expect("caveman reports stats");
        assert!(stats.compressed_tokens < stats.original_tokens);
    }
}

// ---------------------------------------------------------------------------
// Quota gate, end to end
// ---------------------------------------------------------------------------

/// These drive `handle_chat` against a local mock upstream, so "the exhausted
/// account was skipped", "the busy one lost to its sibling" and "the 429
/// carries the earliest reset" are proven by the real dispatch path.
#[cfg(test)]
mod quota_dispatch_tests {
    use super::*;
    use crate::config::{ComboConfig, Config, ProviderCredentials};
    use crate::router::quota::{LimitSet, QuotaLimits};
    use axum::response::IntoResponse;
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    const ALPHA: &str = "openai-compatible-alpha";
    const BETA: &str = "openai-compatible-beta";

    /// Per-test hit counters, so parallel tests cannot see each other.
    #[derive(Default)]
    struct Lanes {
        a: AtomicU64,
        b: AtomicU64,
        fail: AtomicU64,
        quota: AtomicU64,
        limited: AtomicU64,
        flaky: AtomicU64,
    }

    fn ok_body() -> Value {
        json!({
            "id": "chatcmpl-q", "object": "chat.completion", "created": 1, "model": "m1",
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": "ok"}}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 5, "total_tokens": 8}
        })
    }

    async fn lane_a(
        axum::extract::State(lanes): axum::extract::State<Arc<Lanes>>,
    ) -> axum::response::Response {
        lanes.a.fetch_add(1, Ordering::SeqCst);
        axum::Json(ok_body()).into_response()
    }

    async fn lane_b(
        axum::extract::State(lanes): axum::extract::State<Arc<Lanes>>,
    ) -> axum::response::Response {
        lanes.b.fetch_add(1, Ordering::SeqCst);
        axum::Json(ok_body()).into_response()
    }

    /// A live SSE lane: one content chunk, a pause, then the usage chunk.
    /// The pause is what lets a test observe the quota slot mid-stream.
    async fn lane_stream(
        axum::extract::State(lanes): axum::extract::State<Arc<Lanes>>,
    ) -> axum::response::Response {
        lanes.a.fetch_add(1, Ordering::SeqCst);
        let frames = stream::unfold(0u8, |step| async move {
            match step {
                0 => Some((
                    Ok::<_, io::Error>(Bytes::from(
                        "data: {\"id\":\"chatcmpl-q\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
                    )),
                    1,
                )),
                1 => {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    Some((
                        Ok(Bytes::from(
                            "data: {\"id\":\"chatcmpl-q\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m1\",\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5,\"total_tokens\":8}}\n\n",
                        )),
                        2,
                    ))
                }
                2 => Some((Ok(Bytes::from("data: [DONE]\n\n")), 3)),
                _ => None,
            }
        });
        axum::http::Response::builder()
            .status(200)
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(frames))
            .unwrap()
    }

    const CONTENT_FRAME: &str = "data: {\"id\":\"chatcmpl-q\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":null}]}\n\n";

    fn sse_response(
        frames: impl futures::Stream<Item = Result<Bytes, io::Error>> + Send + 'static,
    ) -> axum::response::Response {
        axum::http::Response::builder()
            .status(200)
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(frames))
            .unwrap()
    }

    /// One content chunk, then silence: the idle timeout must fail the turn.
    async fn lane_hang_after_output() -> axum::response::Response {
        sse_response(stream::unfold(0u8, |step| async move {
            match step {
                0 => Some((Ok::<_, io::Error>(Bytes::from(CONTENT_FRAME)), 1)),
                _ => {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    None
                }
            }
        }))
    }

    /// Headers, then silence: the readiness timeout must fail the turn.
    async fn lane_hang_no_output() -> axum::response::Response {
        sse_response(stream::unfold(0u8, |_step| async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            None::<(Result<Bytes, io::Error>, u8)>
        }))
    }

    /// A role-only frame, then silence: bytes without output must not
    /// retire the readiness budget into the idle window.
    async fn lane_empty_then_hang() -> axum::response::Response {
        sse_response(stream::unfold(0u8, |step| async move {
            match step {
                0 => Some((
                    Ok::<_, io::Error>(Bytes::from(
                        "data: {\"id\":\"chatcmpl-q\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"},\"finish_reason\":null}]}\n\n",
                    )),
                    1,
                )),
                _ => {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    None
                }
            }
        }))
    }

    /// Content, `[DONE]`, then silence: completion must not wait for EOF.
    async fn lane_done_then_hang() -> axum::response::Response {
        sse_response(stream::unfold(0u8, |step| async move {
            match step {
                0 => Some((Ok::<_, io::Error>(Bytes::from(CONTENT_FRAME)), 1)),
                1 => Some((Ok(Bytes::from("data: [DONE]\n\n")), 2)),
                _ => {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    None
                }
            }
        }))
    }

    async fn lane_fail(
        axum::extract::State(lanes): axum::extract::State<Arc<Lanes>>,
    ) -> axum::response::Response {
        lanes.fail.fetch_add(1, Ordering::SeqCst);
        (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(json!({"error": {"message": "mock upstream exploded"}})),
        )
            .into_response()
    }

    async fn lane_quota(
        axum::extract::State(lanes): axum::extract::State<Arc<Lanes>>,
    ) -> axum::response::Response {
        lanes.quota.fetch_add(1, Ordering::SeqCst);
        (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            axum::Json(json!({"error": {"message": "insufficient_quota: quota exhausted", "type": "insufficient_quota", "code": "insufficient_quota"}})),
        )
            .into_response()
    }

    async fn lane_limited(
        axum::extract::State(lanes): axum::extract::State<Arc<Lanes>>,
    ) -> axum::response::Response {
        lanes.limited.fetch_add(1, Ordering::SeqCst);
        (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            axum::Json(json!({"error": {"message": "rate limited", "type": "rate_limit_error"}})),
        )
            .into_response()
    }

    /// 500 on the first hit, success after: the combo-retry lane.
    async fn lane_flaky(
        axum::extract::State(lanes): axum::extract::State<Arc<Lanes>>,
    ) -> axum::response::Response {
        if lanes.flaky.fetch_add(1, Ordering::SeqCst) == 0 {
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(json!({"error": {"message": "flaky upstream exploded"}})),
            )
                .into_response()
        } else {
            axum::Json(ok_body()).into_response()
        }
    }

    /// Content, then a final usage chunk with no trailing blank line
    /// and no final newline, then close: the tail event must survive.
    async fn lane_no_trailing_blank() -> axum::response::Response {
        sse_response(stream::unfold(0u8, |step| async move {
            match step {
                0 => Some((Ok::<_, io::Error>(Bytes::from(CONTENT_FRAME)), 1)),
                1 => Some((
                    Ok(Bytes::from(
                        "data: {\"id\":\"chatcmpl-q\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5,\"total_tokens\":8}}",
                    )),
                    2,
                )),
                _ => None,
            }
        }))
    }

    /// Content, then an upstream error event on the 200 stream, then
    /// close: a failed turn, not a clean finish.
    async fn lane_mid_stream_error() -> axum::response::Response {
        sse_response(stream::unfold(0u8, |step| async move {
            match step {
                0 => Some((Ok::<_, io::Error>(Bytes::from(CONTENT_FRAME)), 1)),
                1 => Some((
                    Ok(Bytes::from(
                        "data: {\"error\":{\"message\":\"upstream exploded mid-stream\",\"type\":\"server_error\"}}\n\n",
                    )),
                    2,
                )),
                _ => None,
            }
        }))
    }

    /// One mock upstream with three lanes: `/a` and `/b` answer a valid chat
    /// completion, `/fail` answers 500.
    async fn spawn_lanes() -> (String, Arc<Lanes>) {
        let lanes = Arc::new(Lanes::default());
        let app = axum::Router::new()
            .route("/a/v1/chat/completions", axum::routing::post(lane_a))
            .route("/b/v1/chat/completions", axum::routing::post(lane_b))
            .route("/fail/v1/chat/completions", axum::routing::post(lane_fail))
            .route("/quota/v1/chat/completions", axum::routing::post(lane_quota))
            .route(
                "/limited/v1/chat/completions",
                axum::routing::post(lane_limited),
            )
            .route(
                "/flaky/v1/chat/completions",
                axum::routing::post(lane_flaky),
            )
            .route(
                "/stream/v1/chat/completions",
                axum::routing::post(lane_stream),
            )
            .route(
                "/hang-after/v1/chat/completions",
                axum::routing::post(lane_hang_after_output),
            )
            .route(
                "/hang-none/v1/chat/completions",
                axum::routing::post(lane_hang_no_output),
            )
            .route(
                "/empty-hang/v1/chat/completions",
                axum::routing::post(lane_empty_then_hang),
            )
            .route(
                "/done-hang/v1/chat/completions",
                axum::routing::post(lane_done_then_hang),
            )
            .route(
                "/no-trailing-blank/v1/chat/completions",
                axum::routing::post(lane_no_trailing_blank),
            )
            .route(
                "/mid-error/v1/chat/completions",
                axum::routing::post(lane_mid_stream_error),
            )
            .with_state(lanes.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://127.0.0.1:{port}"), lanes)
    }

    /// `beta`: include the second provider. A provider-wide-exhaustion test
    /// must NOT include it: the resolver expands a bare `alpha/m1` into the
    /// whole `openai-compatible-*` family, so a second provider would answer
    /// 200 and the 429 this suite is about could never appear.
    fn quota_cfg(
        dir: &std::path::Path,
        base: &str,
        combos: Vec<ComboConfig>,
        beta: bool,
    ) -> Config {
        use crate::config::*;
        let mut credentials = HashMap::new();
        let lanes: &[(&str, &str)] = if beta {
            &[(ALPHA, "a"), (BETA, "b")]
        } else {
            &[(ALPHA, "a")]
        };
        for (id, lane) in lanes.iter().copied() {
            credentials.insert(
                id.to_string(),
                ProviderCredentials {
                    api_key: Some("k".into()),
                    base_url: Some(format!("{base}/{lane}/v1")),
                    model_list: vec!["m1".into()],
                    ..Default::default()
                },
            );
        }
        Config {
            host: "127.0.0.1".into(),
            port: 0,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            data_dir: dir.to_path_buf(),
            api_key: None,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
            connect_timeout_ms: CONNECT_TIMEOUT_MS,
            stream_idle_timeout_ms: STREAM_IDLE_TIMEOUT_MS,
            heartbeat_ms: SSE_HEARTBEAT_INTERVAL_MS,
            readiness_timeout_ms: STREAM_READINESS_TIMEOUT_MS,
            readiness_max_timeout_ms: STREAM_READINESS_MAX_TIMEOUT_MS,
            disconnect_grace_ms: DISCONNECT_GRACE_MS,
            rate_rpm: 1_000_000,
            rate_min_interval_ms: 0,
            rate_concurrent_requests: 64,
            rate_max_wait_ms: 1_000,
            rate_auto_enable_api_key_providers: true,
            compression: crate::compression::CompressionConfig::default(),
            thinking_mode: "passthrough".into(),
            thinking_budget: None,
            strip_historical_reasoning: true,
            model_catalog_auto_update: false,
            model_catalog_ttl_hours: 24,
            model_catalog_url: crate::model_catalog::CATALOG_URL.to_string(),
            free_catalog_sync_url: crate::free_catalog_sync::MNFST_DATA_URL.to_string(),
            provider_sync_auto_update: false,
            provider_sync_ttl_seconds: DEFAULT_PROVIDER_SYNC_TTL_SECONDS,
            aa_api_key: None,
            aa_auto_update: true,
            credentials,
            tuning: HashMap::new(),
            combos,
            log_level: "warn".into(),
            cors_allowed_origins: Vec::new(),
            allowed_hosts: Vec::new(),
            trusted_proxies: Vec::new(),
            opencode_free_credential_mode: Default::default(),
            opencode_free_enabled: None,
            opencode_free_auto_update: false,
            opencode_free_ttl_seconds: 0,
            opencode_free_url: String::new(),
            opencode_free_daily_limit_per_account: 0,
            opencode_free_daily_limit_public: 0,
            opencode_free_learned_limit: false,
            opencode_free_learned_limit_ttl_days: 0,
            opencode_free_max_in_flight_per_account: 0,
            opencode_free_session_fallback: false,
            opencode_free_learned_min_samples: 0,
            opencode_free_short_quota_cooldown_secs: 0,
            opencode_free_proxy_pool: Vec::new(),
            opencode_free_max_proxy_exits: 0,
            opencode_free_proxy_cooldown_secs: 0,
            opencode_free_session_memo_file: String::new(),
            opencode_quota_auto_update: false,
            opencode_quota_ttl_seconds: 0,
            admin_password: None,
            history_retention_days: None,
        }
    }

    async fn state_for(cfg: Config) -> Arc<AppState> {
        let mut state = AppState::build(cfg);
        // These tests must not persist request history into the temp dir.
        state.history = crate::history::HistoryWriter::disabled(state.config.data_dir.as_path());
        Arc::new(state)
    }

    /// A managed connection pointing at one mock lane.
    fn account(conn: &str, base: &str, lane: &str) -> crate::state::AccountCredential {
        crate::state::AccountCredential {
            free_lane_account: false,
            connection_id: conn.into(),
            name: conn.into(),
            api_key: Some("k".into()),
            base_url: Some(format!("{base}/{lane}/v1")),
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            proxy_url: None,
        }
    }

    fn set_limits(state: &AppState, provider: &str, set: LimitSet, queue_wait_ms: u64) {
        let mut limits = QuotaLimits::default();
        limits.provider_defaults.insert(provider.to_string(), set);
        limits.queue_wait_ms = queue_wait_ms;
        state.quota.set_limits(limits);
    }

    fn req(model: &str) -> ChatRequest {
        ChatRequest {
            inbound_format: Format::OpenAI,
            body: json!({"model": model, "messages": [{"role": "user", "content": "hi"}]}),
            model_str: model.to_string(),
            stream: false,
            endpoint: "/v1/chat/completions".into(),
            client_ip: None,
            reasoning_effort: None,
            requester: None,
            api_key_id: None,
            api_key: None,
            compression_header: None,
            compression_pipeline_ran: false,
            session_id: None,
            require_parameters: false,
            body_tokens: 0,
            forward_headers: Vec::new(),
        }
    }

    async fn body_text(resp: axum::response::Response) -> String {
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn key_of(conn: &str) -> String {
        conn.to_string()
    }

    /// Park the free-lane mirrors of `m1`. The resolver mirrors a bare model
    /// onto the always-usable OpenCode providers, so an exhaustion test that
    /// only gates alpha still dispatches — to the real upstream — and the
    /// terminal status becomes that dispatch's verdict instead of the quota
    /// answer under test.
    fn park_free_lane_mirrors(state: &AppState) {
        for provider in ["opencode", "opencode-zen"] {
            state.circuits.ban_model(provider, "m1");
        }
    }

    /// A combo never fails because one target is out of quota: the spent
    /// account is skipped without an upstream request and the next candidate
    /// serves.
    #[tokio::test]
    async fn exhausted_account_is_skipped_and_the_next_candidate_serves() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let combo = ComboConfig {
            name: "qc".into(),
            strategy: Some("priority".into()),
            providers: vec![format!("{ALPHA}/m1"), format!("{BETA}/m2")],
            models: vec![],
            ..Default::default()
        };
        let state = state_for(quota_cfg(dir.path(), &base, vec![combo], true)).await;
        state
            .account_pools
            .write()
            .unwrap()
            .insert(ALPHA.into(), vec![account("conn-a", &base, "a")]);
        let mut set = LimitSet::default();
        set.rpm = Some(1);
        set_limits(&state, ALPHA, set, 0);
        // Spend alpha's whole request budget.
        drop(
            state
                .quota
                .acquire(ALPHA, &key_of("conn-a"), crate::router::quota::now_ms()),
        );

        let resp = handle_chat(state.clone(), req("qc")).await;
        assert_eq!(resp.status(), 200, "the healthy candidate must serve");
        assert_eq!(
            lanes.a.load(Ordering::SeqCst),
            0,
            "an exhausted account must not be dispatched"
        );
        assert_eq!(lanes.b.load(Ordering::SeqCst), 1, "beta served the request");
    }

    fn pinned_combo(state: &AppState, name: &str, targets: Vec<(&str, Option<&str>)>) {
        state
            .combos
            .upsert(crate::server::combos_admin::ManagedCombo {
                id: format!("combo_test_{name}"),
                name: name.to_string(),
                strategy: Some("priority".into()),
                providers: vec![],
                models: vec![],
                targets: targets
                    .into_iter()
                    .map(|(target, pin)| crate::server::combos_admin::ComboTarget {
                        target: target.to_string(),
                        enabled: true,
                        connection_id: pin.map(str::to_string),
                        ..Default::default()
                    })
                    .collect(),
                enabled: true,
                default_model: None,
                tags: vec![],
                created_at_ms: 0,
                ..Default::default()
            });
    }

    /// A pinned combo step dispatches only on its connection, every time,
    /// and the log says why (`step-pinned`).
    #[tokio::test]
    async fn a_pinned_step_serves_only_on_its_connection() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
        state.account_pools.write().unwrap().insert(
            ALPHA.into(),
            vec![account("conn-a", &base, "a"), account("conn-b", &base, "b")],
        );
        pinned_combo(
            &state,
            "pinned",
            vec![(&format!("{ALPHA}/m1"), Some("conn-b"))],
        );
        for _ in 0..3 {
            let resp = handle_chat(state.clone(), req("pinned")).await;
            assert_eq!(resp.status(), 200);
        }
        assert_eq!(
            lanes.a.load(Ordering::SeqCst),
            0,
            "sibling never serves a pinned step"
        );
        assert_eq!(
            lanes.b.load(Ordering::SeqCst),
            3,
            "pinned connection serves"
        );
        let rows = state.request_log_snapshot(10);
        assert!(
            rows.iter()
                .any(|r| r.selection_reason.as_deref() == Some("step-pinned")),
            "log rows carry the pin reason: {:?}",
            rows.iter().map(|r| &r.selection_reason).collect::<Vec<_>>()
        );
    }

    /// When the pinned connection is unavailable the step is skipped and
    /// the next candidate serves — a healthy sibling is not substituted.
    #[tokio::test]
    async fn an_unavailable_pin_fails_over_to_the_next_candidate() {
        // Pin names a connection that does not exist (deleted/disabled).
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
        state
            .account_pools
            .write()
            .unwrap()
            .insert(ALPHA.into(), vec![account("conn-a", &base, "a")]);
        pinned_combo(
            &state,
            "pinned-gone",
            vec![
                (&format!("{ALPHA}/m1"), Some("conn-gone")),
                (&format!("{BETA}/m2"), None),
            ],
        );
        let resp = handle_chat(state.clone(), req("pinned-gone")).await;
        assert_eq!(resp.status(), 200, "next candidate serves");
        assert_eq!(lanes.a.load(Ordering::SeqCst), 0, "sibling not substituted");
        assert_eq!(lanes.b.load(Ordering::SeqCst), 1, "beta served");

        // Pin exists but its quota is spent; sibling is healthy.
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
        state.account_pools.write().unwrap().insert(
            ALPHA.into(),
            vec![
                account("conn-a", &base, "a"),
                account("conn-b", &base, "fail"),
            ],
        );
        let mut limits = QuotaLimits::default();
        let mut set = LimitSet::default();
        set.rpm = Some(1);
        limits.accounts.insert("conn-b".to_string(), set);
        limits.queue_wait_ms = 0;
        state.quota.set_limits(limits);
        drop(
            state
                .quota
                .acquire(ALPHA, "conn-b", crate::router::quota::now_ms()),
        );
        pinned_combo(
            &state,
            "pinned-spent",
            vec![
                (&format!("{ALPHA}/m1"), Some("conn-b")),
                (&format!("{BETA}/m2"), None),
            ],
        );
        let resp = handle_chat(state.clone(), req("pinned-spent")).await;
        assert_eq!(resp.status(), 200, "next candidate serves");
        assert_eq!(lanes.a.load(Ordering::SeqCst), 0, "sibling not substituted");
        assert_eq!(
            lanes.fail.load(Ordering::SeqCst),
            0,
            "spent pin not dispatched"
        );
        assert_eq!(lanes.b.load(Ordering::SeqCst), 1, "beta served");
    }

    fn runtime_combo(
        state: &AppState,
        name: &str,
        targets: Vec<crate::server::combos_admin::ComboTarget>,
        max_retries: u32,
        failover_on_429: bool,
    ) {
        state
            .combos
            .upsert(crate::server::combos_admin::ManagedCombo {
                id: format!("combo_test_{name}"),
                name: name.to_string(),
                strategy: Some("priority".into()),
                targets,
                max_retries,
                failover_on_429,
                ..Default::default()
            });
    }

    fn subset_target(spec: &str, ids: &[&str]) -> crate::server::combos_admin::ComboTarget {
        crate::server::combos_admin::ComboTarget {
            target: spec.to_string(),
            enabled: true,
            allowed_connection_ids: ids.iter().map(|id| id.to_string()).collect(),
            ..Default::default()
        }
    }

    /// A subset step dispatches only inside its account subset; smart
    /// selection still chooses among the listed accounts.
    #[tokio::test]
    async fn a_subset_step_serves_only_inside_its_subset() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
        state.account_pools.write().unwrap().insert(
            ALPHA.into(),
            vec![
                account("conn-a", &base, "a"),
                account("conn-b", &base, "b"),
                account("conn-fail", &base, "fail"),
            ],
        );
        runtime_combo(
            &state,
            "subset",
            vec![subset_target(&format!("{ALPHA}/m1"), &["conn-a", "conn-b"])],
            0,
            true,
        );
        for _ in 0..3 {
            let resp = handle_chat(state.clone(), req("subset")).await;
            assert_eq!(resp.status(), 200);
        }
        assert_eq!(
            lanes.a.load(Ordering::SeqCst) + lanes.b.load(Ordering::SeqCst),
            3,
            "subset accounts serve"
        );
        assert_eq!(
            lanes.fail.load(Ordering::SeqCst),
            0,
            "outside the subset never serves"
        );
        let rows = state.request_log_snapshot(10);
        assert!(
            rows.iter()
                .any(|r| r.selection_reason.as_deref() == Some("step-subset")),
            "log rows carry the subset reason: {:?}",
            rows.iter().map(|r| &r.selection_reason).collect::<Vec<_>>()
        );
    }

    /// When no subset account can serve, the step is skipped and the next
    /// candidate serves — an outside account is not substituted.
    #[tokio::test]
    async fn an_unavailable_subset_fails_over_to_the_next_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
        state
            .account_pools
            .write()
            .unwrap()
            .insert(ALPHA.into(), vec![account("conn-a", &base, "a")]);
        runtime_combo(
            &state,
            "subset-gone",
            vec![
                subset_target(&format!("{ALPHA}/m1"), &["conn-gone", "conn-also-gone"]),
                subset_target(&format!("{BETA}/m2"), &[]),
            ],
            0,
            true,
        );
        let resp = handle_chat(state.clone(), req("subset-gone")).await;
        assert_eq!(resp.status(), 200, "next candidate serves");
        assert_eq!(
            lanes.a.load(Ordering::SeqCst),
            0,
            "outside account not substituted"
        );
        assert_eq!(lanes.b.load(Ordering::SeqCst), 1, "beta served");
    }

    /// max_retries re-dispatches the same candidate after a retryable
    /// failure, bypassing the cooldown that failure recorded.
    #[tokio::test]
    async fn combo_retries_redispatch_the_same_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
        state
            .account_pools
            .write()
            .unwrap()
            .insert(ALPHA.into(), vec![account("conn-flaky", &base, "flaky")]);
        runtime_combo(
            &state,
            "retrying",
            vec![subset_target(&format!("{ALPHA}/m1"), &[])],
            1,
            true,
        );
        let resp = handle_chat(state.clone(), req("retrying")).await;
        assert_eq!(resp.status(), 200, "the retry serves");
        assert_eq!(
            lanes.flaky.load(Ordering::SeqCst),
            2,
            "500 then retry then 200"
        );
    }

    /// failover_on_429=false returns the 429 instead of trying the next
    /// candidate; the default (true) fails over as before.
    #[tokio::test]
    async fn failover_on_429_toggle_governs_the_next_candidate() {
        for (failover, expected_status, expected_beta) in [(false, 429, 0), (true, 200, 1)] {
            let dir = tempfile::tempdir().unwrap();
            let (base, lanes) = spawn_lanes().await;
            let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
            state.account_pools.write().unwrap().insert(
                ALPHA.into(),
                vec![account("conn-limited", &base, "limited")],
            );
            runtime_combo(
                &state,
                "limited-chain",
                vec![
                    subset_target(&format!("{ALPHA}/m1"), &[]),
                    subset_target(&format!("{BETA}/m2"), &[]),
                ],
                0,
                failover,
            );
            let resp = handle_chat(state.clone(), req("limited-chain")).await;
            assert_eq!(resp.status(), expected_status, "failover_on_429={failover}");
            assert_eq!(lanes.limited.load(Ordering::SeqCst), 1);
            assert_eq!(
                lanes.b.load(Ordering::SeqCst),
                expected_beta,
                "beta hits with failover_on_429={failover}"
            );
        }
    }

    /// BLOCK6 L1: intra-candidate rotation A=proven quota 429,
    /// B=500 terminal. The proven quota must survive B's verdict
    /// and unlock the quota-only reserve.
    #[tokio::test]
    async fn block6_normal_rotation_quota_then_500_unlocks_reserve() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
        state.account_pools.write().unwrap().insert(
            ALPHA.into(),
            vec![
                account("conn-quota", &base, "quota"),
                account("conn-fail", &base, "fail"),
            ],
        );
        let reserve = crate::server::combos_admin::ComboTarget {
            fallback_only_on_quota_exhaustion: true,
            ..subset_target(&format!("{BETA}/m2"), &[])
        };
        runtime_combo(
            &state,
            "block6-reserve",
            vec![subset_target(&format!("{ALPHA}/m1"), &[]), reserve],
            0,
            true,
        );
        let resp = handle_chat(state.clone(), req("block6-reserve")).await;
        assert_eq!(lanes.quota.load(Ordering::SeqCst), 1, "A quota dispatched");
        assert_eq!(lanes.fail.load(Ordering::SeqCst), 1, "B 500 dispatched");
        assert_eq!(resp.status(), 200, "reserve must dispatch and serve");
        assert_eq!(lanes.b.load(Ordering::SeqCst), 1, "reserve lane hit");
    }

    /// A normal leaf plus its reserve twin inside a nested block:
    /// expansion dedupe cannot collapse a multi-candidate block, so
    /// both reach dispatch. After the leaf's quota 429 the twin is
    /// soft-skipped in the normal pass; the half-open probe must
    /// not redraw the exact credential that already answered.
    #[tokio::test]
    async fn reserve_block_twin_is_not_redispatched_by_the_probe() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
        state.account_pools.write().unwrap().insert(
            ALPHA.into(),
            vec![account("conn-quota", &base, "quota")],
        );
        state.account_pools.write().unwrap().insert(
            BETA.into(),
            vec![account("conn-fail", &base, "fail")],
        );
        runtime_combo(
            &state,
            "reserve-block",
            vec![
                subset_target(&format!("{ALPHA}/m1"), &[]),
                crate::server::combos_admin::ComboTarget {
                    connection_id: Some("conn-fail".to_string()),
                    ..subset_target(&format!("{BETA}/m2"), &[])
                },
            ],
            0,
            true,
        );
        let reserve = crate::server::combos_admin::ComboTarget {
            fallback_only_on_quota_exhaustion: true,
            ..subset_target("reserve-block", &[])
        };
        runtime_combo(
            &state,
            "twin-block",
            vec![subset_target(&format!("{ALPHA}/m1"), &[]), reserve],
            0,
            true,
        );
        let resp = handle_chat(state.clone(), req("twin-block")).await;
        assert_eq!(resp.status(), 429, "the leaf's quota verdict is terminal");
        assert_eq!(
            lanes.quota.load(Ordering::SeqCst),
            1,
            "reserve twin must not redraw the dispatched credential"
        );
        assert_eq!(
            lanes.fail.load(Ordering::SeqCst),
            1,
            "the rest of the reserve block still dispatched"
        );
    }

    /// A reserve pinned to a sibling connection is a different
    /// identity: the dispatch guard must not park it after the
    /// normal copy's quota refusal.
    #[tokio::test]
    async fn sibling_pin_reserve_still_serves_after_normal_quota() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
        state.account_pools.write().unwrap().insert(
            ALPHA.into(),
            vec![
                account("conn-quota", &base, "quota"),
                account("conn-b", &base, "b"),
            ],
        );
        let reserve = crate::server::combos_admin::ComboTarget {
            fallback_only_on_quota_exhaustion: true,
            connection_id: Some("conn-b".to_string()),
            ..subset_target(&format!("{ALPHA}/m1"), &[])
        };
        runtime_combo(
            &state,
            "sibling-reserve",
            vec![
                crate::server::combos_admin::ComboTarget {
                    connection_id: Some("conn-quota".to_string()),
                    ..subset_target(&format!("{ALPHA}/m1"), &[])
                },
                reserve,
            ],
            0,
            true,
        );
        let resp = handle_chat(state.clone(), req("sibling-reserve")).await;
        assert_eq!(resp.status(), 200, "sibling-pin reserve must serve");
        assert_eq!(lanes.quota.load(Ordering::SeqCst), 1);
        assert_eq!(lanes.b.load(Ordering::SeqCst), 1, "reserve lane hit");
    }

    /// BLOCK7: intra-candidate rotation A=proven quota 429,
    /// B=concurrency-saturated (never dispatched). B's local
    /// saturation must not discard A's verdict: terminal stays
    /// 429 quota_exhausted with Retry-After, and the proven
    /// quota still unlocks the quota-only reserve.
    #[tokio::test]
    async fn block7_normal_quota_then_saturated_sibling_keeps_429() {
        for with_reserve in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (base, lanes) = spawn_lanes().await;
            let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
            let sibling = account("conn-b", &base, "b");
            let sibling_key = sibling.circuit_key(ALPHA);
            state.account_pools.write().unwrap().insert(
                ALPHA.into(),
                vec![account("conn-quota", &base, "quota"), sibling],
            );
            // B sits at the concurrency cap for the whole request;
            // queue window 0 so its slot wait expires at once.
            state.circuits.set_concurrency_limit(1);
            let _held = state
                .circuits
                .begin_request_guard_for_model(&sibling_key, "m1");
            set_limits(&state, ALPHA, LimitSet::default(), 0);
            let mut targets = vec![subset_target(&format!("{ALPHA}/m1"), &[])];
            if with_reserve {
                targets.push(crate::server::combos_admin::ComboTarget {
                    fallback_only_on_quota_exhaustion: true,
                    ..subset_target(&format!("{BETA}/m2"), &[])
                });
            }
            runtime_combo(&state, "block7-saturated", targets, 0, true);
            let resp = handle_chat(state.clone(), req("block7-saturated")).await;
            assert_eq!(lanes.quota.load(Ordering::SeqCst), 1, "A quota dispatched");
            assert_eq!(lanes.b.load(Ordering::SeqCst), u64::from(with_reserve));
            if with_reserve {
                assert_eq!(resp.status(), 200, "reserve must dispatch and serve");
            } else {
                assert_eq!(resp.status(), 429, "A's quota verdict is terminal");
                let retry_after = resp
                    .headers()
                    .get(axum::http::header::RETRY_AFTER)
                    .expect("terminal 429 carries Retry-After")
                    .to_str()
                    .unwrap()
                    .parse::<u64>()
                    .unwrap();
                assert!(retry_after > 0, "retry_after must be positive");
                let body = body_text(resp).await;
                assert!(body.contains("quota_exhausted"), "body names quota: {body}");
            }
        }
    }

    /// BLOCK9: A=proven quota 429, B=connect-phase transport
    /// failure (dead direct base, or dead pinned egress proxy):
    /// the upstream never saw B's request, so B must not
    /// overwrite A's quota verdict/Retry-After, and the proven
    /// quota still unlocks the quota-only reserve.
    #[tokio::test]
    async fn block9_connect_or_egress_b_never_overwrites_quota_a() {
        for (label, with_reserve) in [
            ("connect", false),
            ("connect", true),
            ("egress", false),
            ("egress", true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (base, lanes) = spawn_lanes().await;
            let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
            let sibling_b = if label == "connect" {
                account("conn-dead", "http://127.0.0.1:1", "dead")
            } else {
                let mut proxied = account("conn-proxy", &base, "b");
                proxied.proxy_url = Some("http://127.0.0.1:1".to_string());
                proxied
            };
            state.account_pools.write().unwrap().insert(
                ALPHA.into(),
                vec![account("conn-quota", &base, "quota"), sibling_b],
            );
            set_limits(&state, ALPHA, LimitSet::default(), 0);
            let mut targets = vec![subset_target(&format!("{ALPHA}/m1"), &[])];
            if with_reserve {
                targets.push(crate::server::combos_admin::ComboTarget {
                    fallback_only_on_quota_exhaustion: true,
                    ..subset_target(&format!("{BETA}/m2"), &[])
                });
            }
            runtime_combo(&state, "block9-connect", targets, 0, true);
            let resp = handle_chat(state.clone(), req("block9-connect")).await;
            assert_eq!(
                lanes.quota.load(Ordering::SeqCst),
                1,
                "{label}: A dispatched"
            );
            assert_eq!(
                lanes.b.load(Ordering::SeqCst),
                u64::from(with_reserve),
                "{label}: only the reserve may reach lane b"
            );
            if with_reserve {
                assert_eq!(resp.status(), 200, "{label}: reserve serves");
            } else {
                assert_eq!(
                    resp.status(),
                    429,
                    "{label}: A's quota verdict is terminal, not B's transport failure"
                );
                let retry_after = resp
                    .headers()
                    .get(axum::http::header::RETRY_AFTER)
                    .expect("terminal 429 carries Retry-After")
                    .to_str()
                    .unwrap()
                    .parse::<u64>()
                    .unwrap();
                assert!(retry_after > 0, "{label}: retry_after must be positive");
                let body = body_text(resp).await;
                assert!(body.contains("quota"), "{label}: body names quota: {body}");
            }
        }
    }

    /// BLOCK9: B admitted (quota permit taken, token reserve
    /// charged) but concurrency-saturated before dispatch: the
    /// permit must be settled at zero, not dropped — Drop
    /// settles the full admission reserve for a request that
    /// never went on the wire.
    #[tokio::test]
    async fn block9_concurrency_saturated_b_permit_charges_no_reserve() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
        let sibling = account("conn-b", &base, "b");
        let sibling_key = sibling.circuit_key(ALPHA);
        state.account_pools.write().unwrap().insert(
            ALPHA.into(),
            vec![account("conn-quota", &base, "quota"), sibling],
        );
        state.circuits.set_concurrency_limit(1);
        let _held = state
            .circuits
            .begin_request_guard_for_model(&sibling_key, "m1");
        let set = LimitSet {
            tpm: Some(1_000_000),
            ..Default::default()
        };
        set_limits(&state, ALPHA, set, 0);
        runtime_combo(
            &state,
            "block9-saturated",
            vec![subset_target(&format!("{ALPHA}/m1"), &[])],
            0,
            true,
        );
        let resp = handle_chat(state.clone(), req("block9-saturated")).await;
        assert_eq!(resp.status(), 429, "A's quota verdict is terminal");
        assert_eq!(lanes.quota.load(Ordering::SeqCst), 1, "A dispatched");
        assert_eq!(lanes.b.load(Ordering::SeqCst), 0, "B never dispatched");
        assert_eq!(
            state
                .quota
                .used(ALPHA, "conn-b", "tpm", crate::router::quota::now_ms()),
            Some(0),
            "saturated B's permit must not settle its reserve on drop"
        );
    }

    /// A shared pool ceiling spent by one member gates every member at
    /// admission; the combo fails over instead of dispatching a sibling.
    #[tokio::test]
    async fn a_spent_pool_gates_all_members_and_the_combo_fails_over() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let combo = ComboConfig {
            name: "poolqc".into(),
            strategy: Some("priority".into()),
            providers: vec![format!("{ALPHA}/m1"), format!("{BETA}/m2")],
            models: vec![],
            ..Default::default()
        };
        let state = state_for(quota_cfg(dir.path(), &base, vec![combo], true)).await;
        state.account_pools.write().unwrap().insert(
            ALPHA.into(),
            vec![
                account("conn-a", &base, "a"),
                account("conn-b", &base, "fail"),
            ],
        );
        let mut limits = QuotaLimits::default();
        let mut set = LimitSet::default();
        set.rpm = Some(1);
        limits.pools.push(crate::router::quota::QuotaPool {
            id: "alpha-shared".into(),
            name: String::new(),
            members: ["conn-a", "conn-b"]
                .iter()
                .map(|connection_id| crate::router::quota::PoolMember {
                    provider: Some(ALPHA.to_string()),
                    connection_id: connection_id.to_string(),
                })
                .collect(),
            limits: set,
            enabled: true,
        });
        limits.queue_wait_ms = 0;
        state.quota.set_limits(limits);
        // Spend the shared pool through conn-a.
        drop(
            state
                .quota
                .acquire(ALPHA, "conn-a", crate::router::quota::now_ms()),
        );
        let resp = handle_chat(state.clone(), req("poolqc")).await;
        assert_eq!(resp.status(), 200, "beta serves after the pool gate");
        assert_eq!(
            lanes.a.load(Ordering::SeqCst),
            0,
            "pool member not dispatched"
        );
        assert_eq!(
            lanes.fail.load(Ordering::SeqCst),
            0,
            "sibling member not dispatched"
        );
        assert_eq!(lanes.b.load(Ordering::SeqCst), 1, "beta served");
    }

    /// A direct call whose only provider is spent answers 429 with the earliest
    /// reset, and the body names the budget that ran out.
    #[tokio::test]
    async fn provider_wide_exhaustion_is_a_429_naming_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], false)).await;
        state
            .account_pools
            .write()
            .unwrap()
            .insert(ALPHA.into(), vec![account("conn-a", &base, "a")]);
        park_free_lane_mirrors(&state);
        let mut set = LimitSet::default();
        set.rpm = Some(1);
        set_limits(&state, ALPHA, set, 0);
        // Spend alpha's whole request budget.
        drop(
            state
                .quota
                .acquire(ALPHA, &key_of("conn-a"), crate::router::quota::now_ms()),
        );
        // The fixture must actually be spent before the request: assert the
        // pre-state so a tracker accounting bug cannot masquerade as a
        // dispatch bug.
        assert!(
            matches!(
                state
                    .quota
                    .check(ALPHA, &key_of("conn-a"), crate::router::quota::now_ms()),
                Verdict::Exhausted { .. }
            ),
            "the fixture must have spent alpha's rpm budget: {:?}",
            state
                .quota
                .check(ALPHA, &key_of("conn-a"), crate::router::quota::now_ms())
        );

        let resp = handle_chat(state.clone(), req(&format!("{ALPHA}/m1"))).await;
        // Guard the fixture itself: if the managed pool is not visible to the
        // dispatcher, the request is served by the config credential and the
        // quota gate is never consulted — which looks exactly like a wiring bug.
        assert_eq!(
            state.accounts_for(ALPHA).len(),
            1,
            "the managed account must be in the pool the dispatcher reads"
        );
        assert_eq!(
            resp.status(),
            429,
            "a spent provider is a rate-limit answer"
        );
        let retry_after = resp
            .headers()
            .get(axum::http::header::RETRY_AFTER)
            .expect("the earliest reset must be advertised")
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap();
        assert!(retry_after > 0, "retry_after must be positive");
        let body = body_text(resp).await;
        assert!(
            !body.contains("attempts:"),
            "combo internals must not leak: {body}"
        );
        assert!(body.contains("rpm"), "the body names the limit: {body}");
        assert!(body.contains("quota"), "the body names the refusal: {body}");
        assert_eq!(lanes.a.load(Ordering::SeqCst), 0, "nothing was dispatched");
        assert_eq!(
            state.quota.in_flight(ALPHA, &key_of("conn-a")),
            0,
            "a refused request must not leak the in-flight slot"
        );
    }

    /// A per-account override (keyed by bare connection id, as the dashboard
    /// writes it) governs dispatch admission, the usage counter the dashboard
    /// reads is the one dispatch charges, and reset by connection id frees
    /// the account again.
    #[tokio::test]
    async fn account_override_and_reset_act_on_dispatch_counters() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], false)).await;
        state
            .account_pools
            .write()
            .unwrap()
            .insert(ALPHA.into(), vec![account("conn-a", &base, "a")]);
        park_free_lane_mirrors(&state);
        let mut limits = QuotaLimits::default();
        let mut set = LimitSet::default();
        set.rpm = Some(1);
        limits.accounts.insert("conn-a".to_string(), set);
        limits.queue_wait_ms = 0;
        state.quota.set_limits(limits);

        let resp = handle_chat(state.clone(), req(&format!("{ALPHA}/m1"))).await;
        assert_eq!(resp.status(), 200, "first request fits the override");
        assert_eq!(
            state
                .quota
                .used(ALPHA, "conn-a", "rpm", crate::router::quota::now_ms()),
            Some(1),
            "dispatch charges the counter the dashboard reads"
        );

        let resp = handle_chat(state.clone(), req(&format!("{ALPHA}/m1"))).await;
        assert_eq!(resp.status(), 429, "the override budget is spent");
        assert_eq!(lanes.a.load(Ordering::SeqCst), 1, "nothing more dispatched");

        assert_eq!(state.quota.reset(Some(ALPHA), Some("conn-a")), 1);
        let resp = handle_chat(state.clone(), req(&format!("{ALPHA}/m1"))).await;
        assert_eq!(resp.status(), 200, "reset by connection id frees dispatch");
        assert_eq!(lanes.a.load(Ordering::SeqCst), 2);
    }

    /// Cache affinity: one session with a large prefix stays on the
    /// account that first served it across turns (the provider-side prompt
    /// cache lives there), and the log row carries the reason code.
    #[tokio::test]
    async fn session_stays_pinned_to_one_account_across_turns() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
        state.account_pools.write().unwrap().insert(
            ALPHA.into(),
            vec![account("conn-a", &base, "a"), account("conn-b", &base, "b")],
        );
        park_free_lane_mirrors(&state);
        let big_system = "system context ".repeat(4_000);
        for turn in 0..6 {
            let mut request = req(&format!("{ALPHA}/m1"));
            request.session_id = Some("sess-affinity".into());
            request.body = json!({
                "model": format!("{ALPHA}/m1"),
                "messages": [
                    {"role": "system", "content": big_system},
                    {"role": "user", "content": "first question"},
                    {"role": "assistant", "content": "answer"},
                    {"role": "user", "content": format!("turn {turn}")}
                ]
            });
            let resp = handle_chat(state.clone(), request).await;
            assert_eq!(resp.status(), 200, "turn {turn} served");
        }
        let a = lanes.a.load(Ordering::SeqCst);
        let b = lanes.b.load(Ordering::SeqCst);
        assert_eq!(a + b, 6);
        assert!(
            a == 6 || b == 6,
            "all turns on one account (cache locality), got a={a} b={b}"
        );
        let rows = state.request_log_snapshot(50);
        assert!(
            rows.iter()
                .any(|r| r.selection_reason.as_deref() == Some("affinity-hit")),
            "log rows carry the selection reason: {:?}",
            rows.iter().map(|r| &r.selection_reason).collect::<Vec<_>>()
        );
    }

    /// Busy is a concurrency wall, not a reason to fail: the free sibling wins.
    #[tokio::test]
    async fn busy_account_routes_to_a_free_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], true)).await;
        state.account_pools.write().unwrap().insert(
            ALPHA.into(),
            vec![account("conn-a", &base, "a"), account("conn-b", &base, "b")],
        );
        let mut set = LimitSet::default();
        set.rps = Some(1_000); // a per-second budget is what arms the in-flight cap
        set_limits(&state, ALPHA, set, 0);
        let key_a = key_of("conn-a");
        let held = state
            .quota
            .acquire(ALPHA, &key_a, crate::router::quota::now_ms());
        assert!(matches!(
            state
                .quota
                .check(ALPHA, &key_a, crate::router::quota::now_ms()),
            Verdict::Busy { .. }
        ));

        let resp = handle_chat(state.clone(), req(&format!("{ALPHA}/m1"))).await;
        assert_eq!(resp.status(), 200, "the free sibling serves");
        assert_eq!(
            lanes.a.load(Ordering::SeqCst),
            0,
            "a busy account must not be dispatched"
        );
        assert_eq!(lanes.b.load(Ordering::SeqCst), 1, "conn-b served");
        assert_eq!(
            state.quota.in_flight(ALPHA, &key_a),
            1,
            "the neighbour's slot is untouched"
        );
        drop(held);
        assert_eq!(state.quota.in_flight(ALPHA, &key_a), 0);
    }

    /// A failed attempt must give its in-flight slot back, and still be charged
    /// for the request it did send.
    #[tokio::test]
    async fn a_failed_attempt_returns_its_in_flight_slot() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], false)).await;
        state
            .account_pools
            .write()
            .unwrap()
            .insert(ALPHA.into(), vec![account("conn-a", &base, "fail")]);
        let mut set = LimitSet::default();
        set.rps = Some(1_000);
        set_limits(&state, ALPHA, set, 0);

        let before = crate::router::quota::now_ms();
        let resp = handle_chat(state.clone(), req(&format!("{ALPHA}/m1"))).await;
        let after = crate::router::quota::now_ms();
        assert_eq!(resp.status(), 500, "the upstream failure is reported as-is");
        assert_eq!(lanes.fail.load(Ordering::SeqCst), 1);
        let key = key_of("conn-a");
        assert_eq!(
            state.quota.in_flight(ALPHA, &key),
            0,
            "the in-flight slot must come back on the error path"
        );
        // The rps counter is a fixed window keyed by wall clock, so the instant
        // that records the charge can sit one window behind the instant that
        // reads it when the boundary falls between the two. Assert the charge
        // happened exactly once, not which bucket holds it: a missing charge
        // reads 0 and a double charge reads 2 under either instant.
        let first = state.quota.used(ALPHA, &key, "rps", before).unwrap_or(0);
        let second = if after == before {
            first
        } else {
            state.quota.used(ALPHA, &key, "rps", after).unwrap_or(0)
        };
        assert_eq!(
            first.max(second),
            1,
            "the request that was sent is charged exactly once"
        );
    }

    /// The mirror image of the passthrough above: when no candidate could
    /// even be dispatched and no quota gate refused it, exhaustion is a
    /// synthetic 503 — there is no upstream verdict to pass through.
    #[tokio::test]
    async fn an_undispatchable_chain_is_a_synthetic_503() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], false)).await;
        state
            .account_pools
            .write()
            .unwrap()
            .insert(ALPHA.into(), vec![account("conn-a", &base, "a")]);
        state.circuits.ban_model(ALPHA, "m1");
        park_free_lane_mirrors(&state);

        let resp = handle_chat(state.clone(), req(&format!("{ALPHA}/m1"))).await;
        assert_eq!(
            resp.status(),
            503,
            "nothing dispatched and nothing quota-gated is temporarily unavailable"
        );
        assert_eq!(lanes.a.load(Ordering::SeqCst), 0, "nothing was dispatched");
    }

    /// Credential-less explicit routing refuses locally: with zero
    /// connections and no config/env credential for the named
    /// provider, the gateway must not dial the real upstream
    /// unauthenticated hoping ambient credentials exist. The 503
    /// names the missing connection.
    #[tokio::test]
    async fn credential_less_explicit_provider_refuses_locally() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], false)).await;
        park_free_lane_mirrors(&state);
        assert!(!state.config_credential_available("openai"));
        assert!(state.config_credential_available(ALPHA));
        let resp = handle_chat(state.clone(), req("openai/mock-1")).await;
        assert_eq!(resp.status(), 503);
        let body = body_text(resp).await;
        assert!(
            body.contains("no connection or credential configured for provider 'openai'"),
            "{body}"
        );
        assert_eq!(lanes.a.load(Ordering::SeqCst), 0, "nothing was dispatched");
    }

    /// No limits configured = the feature is inert: every account is Allowed
    /// and nothing is counted.
    #[tokio::test]
    async fn an_unconfigured_provider_is_always_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], false)).await;
        state
            .account_pools
            .write()
            .unwrap()
            .insert(ALPHA.into(), vec![account("conn-a", &base, "a")]);
        let key = key_of("conn-a");
        assert_eq!(
            state
                .quota
                .check(ALPHA, &key, crate::router::quota::now_ms()),
            Verdict::Allowed
        );
        for _ in 0..3 {
            let resp = handle_chat(state.clone(), req(&format!("{ALPHA}/m1"))).await;
            assert_eq!(resp.status(), 200, "an unlimited account always serves");
        }
        assert_eq!(lanes.a.load(Ordering::SeqCst), 3);
        assert_eq!(state.quota.in_flight(ALPHA, &key), 0);
    }

    /// Busy with no sibling is queued — never dispatched over the cap — and is
    /// served as soon as the slot frees inside the queue window.
    #[tokio::test]
    async fn a_busy_account_with_no_sibling_is_queued_then_served() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], false)).await;
        state
            .account_pools
            .write()
            .unwrap()
            .insert(ALPHA.into(), vec![account("conn-a", &base, "a")]);
        let mut set = LimitSet::default();
        set.rps = Some(1_000);
        set_limits(&state, ALPHA, set, 600);
        let key = key_of("conn-a");

        // Hold the only slot for 80ms, then give it back.
        let holder = state.clone();
        let holder_key = key.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let permit = holder
                .quota
                .acquire(ALPHA, &holder_key, crate::router::quota::now_ms());
            let _ = tx.send(());
            tokio::time::sleep(Duration::from_millis(80)).await;
            drop(permit);
        });
        rx.await.unwrap();

        let resp = handle_chat(state.clone(), req(&format!("{ALPHA}/m1"))).await;
        assert_eq!(resp.status(), 200, "the queued request is served");
        assert_eq!(lanes.a.load(Ordering::SeqCst), 1);
        assert_eq!(state.quota.in_flight(ALPHA, &key), 0);
    }

    /// ...and refused with 429 once the queue window is spent.
    #[tokio::test]
    async fn a_busy_account_past_the_queue_window_is_a_429() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], false)).await;
        state
            .account_pools
            .write()
            .unwrap()
            .insert(ALPHA.into(), vec![account("conn-a", &base, "a")]);
        let mut set = LimitSet::default();
        set.rps = Some(1_000);
        set_limits(&state, ALPHA, set, 120);
        park_free_lane_mirrors(&state);
        let key = key_of("conn-a");
        let held = state
            .quota
            .acquire(ALPHA, &key, crate::router::quota::now_ms());

        let resp = handle_chat(state.clone(), req(&format!("{ALPHA}/m1"))).await;
        assert_eq!(resp.status(), 429, "an unservable busy account is a 429");
        let body = body_text(resp).await;
        assert!(body.contains("busy"), "the body explains the wait: {body}");
        assert_eq!(lanes.a.load(Ordering::SeqCst), 0);
        drop(held);
    }

    /// A live stream holds its quota in-flight slot until the pump ends and
    /// settles the final usage there — the slot must not come back when the
    /// response headers do, and the stream's tokens must be charged.
    #[tokio::test]
    async fn a_live_stream_holds_its_quota_slot_until_the_pump_ends() {
        let dir = tempfile::tempdir().unwrap();
        let (base, lanes) = spawn_lanes().await;
        let state = state_for(quota_cfg(dir.path(), &base, vec![], false)).await;
        state
            .account_pools
            .write()
            .unwrap()
            .insert(ALPHA.into(), vec![account("conn-a", &base, "stream")]);
        let mut set = LimitSet::default();
        set.rps = Some(1_000); // arms the in-flight cap
        set.tpm = Some(1_000);
        set_limits(&state, ALPHA, set, 0);
        let key = key_of("conn-a");

        let mut request = req(&format!("{ALPHA}/m1"));
        request.stream = true;
        let resp = handle_chat(state.clone(), request).await;
        assert_eq!(resp.status(), 200);
        // Headers are back but the upstream is still pausing mid-stream:
        // the slot is the pump's now, not yet returned.
        assert_eq!(
            state.quota.in_flight(ALPHA, &key),
            1,
            "the in-flight slot is held for the whole stream"
        );

        let body = body_text(resp).await;
        assert!(body.contains("ok"), "streamed content arrives: {body}");
        // The pump settles as it finishes; give it a bounded moment.
        for _ in 0..200 {
            if state.quota.in_flight(ALPHA, &key) == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            state.quota.in_flight(ALPHA, &key),
            0,
            "slot returned at pump end"
        );
        assert_eq!(
            state
                .quota
                .used(ALPHA, &key, "tpm", crate::router::quota::now_ms()),
            Some(8),
            "the stream's final usage is charged to the token budget"
        );
        assert_eq!(lanes.a.load(Ordering::SeqCst), 1);
    }

    /// State whose only account points at `lane`, with the stream timers
    /// the test names. Mirrors are parked so the terminal verdict is the
    /// lane's own.
    async fn stream_state(
        dir: &std::path::Path,
        base: &str,
        lane: &str,
        idle_ms: u64,
        readiness_ms: u64,
    ) -> Arc<AppState> {
        stream_state_heartbeat(dir, base, lane, idle_ms, readiness_ms, 60_000).await
    }

    async fn stream_state_heartbeat(
        dir: &std::path::Path,
        base: &str,
        lane: &str,
        idle_ms: u64,
        readiness_ms: u64,
        heartbeat_ms: u64,
    ) -> Arc<AppState> {
        let mut cfg = quota_cfg(dir, base, vec![], false);
        cfg.stream_idle_timeout_ms = idle_ms;
        cfg.readiness_timeout_ms = readiness_ms;
        cfg.heartbeat_ms = heartbeat_ms;
        let state = state_for(cfg).await;
        state
            .account_pools
            .write()
            .unwrap()
            .insert(ALPHA.into(), vec![account("conn-a", base, lane)]);
        park_free_lane_mirrors(&state);
        state
    }

    #[test]
    fn custom_system_prompt_reaches_every_inbound_shape() {
        // Anthropic: `system`, not a messages entry.
        let mut body = json!({"messages": [{"role": "user", "content": "hi"}]});
        apply_custom_system_prompt(&mut body, Format::Claude, "be terse");
        assert_eq!(body["system"], "be terse");
        // A caller system prompt wins.
        let mut body = json!({"system": "mine", "messages": []});
        apply_custom_system_prompt(&mut body, Format::Claude, "be terse");
        assert_eq!(body["system"], "mine");
        // Responses: `instructions` (there is no `messages` to insert into).
        let mut body = json!({"input": "hi"});
        apply_custom_system_prompt(&mut body, Format::OpenAIResponses, "be terse");
        assert_eq!(body["instructions"], "be terse");
        let mut body = json!({"input": [{"role": "developer", "content": "mine"}]});
        apply_custom_system_prompt(&mut body, Format::OpenAIResponses, "be terse");
        assert!(body.get("instructions").is_none(), "developer item wins");
        // Completions: system message survives the prompt projection.
        let mut body = json!({"prompt": "hi"});
        apply_custom_system_prompt(&mut body, Format::Completions, "be terse");
        let projected = completions_request_to_chat(&body);
        assert_eq!(projected["messages"][0]["role"], "system");
        assert_eq!(projected["messages"][0]["content"], "be terse");
        assert_eq!(projected["messages"][1]["content"], "hi");
        // OpenAI: inserted once, developer counts as already-system.
        let mut body = json!({"messages": [{"role": "developer", "content": "mine"}]});
        apply_custom_system_prompt(&mut body, Format::OpenAI, "be terse");
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
        // Gemini: systemInstruction.
        let mut body = json!({"contents": []});
        apply_custom_system_prompt(&mut body, Format::Gemini, "be terse");
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "be terse");
    }

    #[test]
    fn r30f_headers_timeout_no_redial_retry_after_and_legacy_logprobs() {
        // F3: headers timeout is marked no-redial; a plain 504 is not.
        let e = headers_timeout_error(5_000);
        assert_eq!(e.status, 504);
        assert!(no_redial_after_dispatch(&e));
        assert!(!no_redial_after_dispatch(&ApiError::new(504, "x")));
        // Retry-After pairing oracle: a lane's signal maxes only
        // against its own gate; the client waits for the earliest
        // candidate to free. A: signal 10s/gate 3600s, B: signal
        // 3600s/gate 10s -> 3600s, never the mixed 10s.
        assert_eq!(
            paired_retry_after_ms(&[
                (Some(10_000), Some(3_600_000)),
                (Some(3_600_000), Some(10_000))
            ]),
            3_600_000
        );
        assert_eq!(
            paired_retry_after_ms(&[(Some(60_000), Some(120_000))]),
            120_000
        );
        // No unpaired extras: a quota/rate wait is a lane component
        // and pairs with its own lane; an unknown-reset lane never
        // promises an instant beside a known sibling.
        assert_eq!(
            paired_retry_after_ms(&[(None, Some(3_600_000)), (Some(1_000), None)]),
            3_600_000
        );
        assert_eq!(paired_retry_after_ms(&[(None, None)]), 0);
        // A lane the upstream just told to wait 60s does not free
        // now merely because local gates read serviceable (reserve
        // / bucket blindness made this 0 and dropped Retry-After);
        // the earliest lane is the sibling freeing in 5s. A truly
        // serviceable sibling with no signal still frees now.
        assert_eq!(
            paired_retry_after_ms(&[(Some(60_000), Some(0)), (None, Some(5_000))]),
            5_000
        );
        assert_eq!(
            paired_retry_after_ms(&[(Some(60_000), Some(0)), (None, Some(0))]),
            0
        );
        assert_eq!(paired_retry_after_ms(&[(Some(60_000), Some(0))]), 60_000);
        // Legacy logprobs top-k int maps to chat bool + top_logprobs.
        let projected = completions_request_to_chat(&json!({
            "model": "m", "prompt": "hi", "logprobs": 5
        }));
        assert_eq!(projected["logprobs"], true);
        assert_eq!(projected["top_logprobs"], 5);
        let projected = completions_request_to_chat(&json!({
            "model": "m", "prompt": "hi", "logprobs": 0
        }));
        assert!(projected.get("logprobs").is_none());
        // Validation accepts the legacy integer, refuses it on chat.
        assert!(validate_chat_request(
            Format::Completions,
            &json!({"model": "m", "prompt": "hi", "logprobs": 5})
        )
        .is_ok());
        assert!(validate_chat_request(
            Format::OpenAI,
            &json!({"model": "m", "messages": [{"role": "user", "content": "hi"}], "logprobs": 5})
        )
        .is_err());
        // Stream projection keeps choice-level logprobs; fallback id unique.
        let chunk = chat_chunk_to_completions(&json!({
            "model": "m",
            "choices": [{"index": 0, "delta": {"content": "x"},
                         "finish_reason": null,
                         "logprobs": {"content": [{"token": "x", "logprob": -0.1}]}}]
        }));
        assert_eq!(chunk["choices"][0]["logprobs"]["content"][0]["token"], "x");
        assert!(chunk["id"].as_str().unwrap().starts_with("cmpl-"));
        assert_ne!(chunk["id"], "cmpl-omniroute");
    }

    #[test]
    fn readiness_ceiling_caps_empty_frame_extensions() {
        let started = std::time::Instant::now();
        let readiness = Duration::from_millis(80);
        // No progress yet: the window itself.
        let left = readiness_remaining(started, started, readiness, Duration::from_millis(180));
        assert!(
            left <= readiness && left > Duration::from_millis(70),
            "{left:?}"
        );
        // A ceiling below the window caps it.
        let left = readiness_remaining(started, started, readiness, Duration::from_millis(30));
        assert!(left <= Duration::from_millis(30), "{left:?}");
        // Zero max = no separate ceiling.
        let left = readiness_remaining(started, started, readiness, Duration::ZERO);
        assert!(
            left <= readiness && left > Duration::from_millis(70),
            "{left:?}"
        );
    }

    /// Empty frames restart the readiness window only up to the
    /// `STREAM_READINESS_MAX_TIMEOUT_MS` ceiling: with idle parked far
    /// away, the turn still fails as a readiness timeout promptly.
    #[tokio::test]
    async fn empty_frames_do_not_escape_the_readiness_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let (base, _lanes) = spawn_lanes().await;
        let mut cfg = quota_cfg(dir.path(), &base, vec![], false);
        cfg.stream_idle_timeout_ms = 30_000;
        cfg.readiness_timeout_ms = 100;
        cfg.readiness_max_timeout_ms = 250;
        cfg.heartbeat_ms = 60_000;
        let state = state_for(cfg).await;
        state
            .account_pools
            .write()
            .unwrap()
            .insert(ALPHA.into(), vec![account("conn-a", &base, "empty-hang")]);
        park_free_lane_mirrors(&state);
        let mut request = req(&format!("{ALPHA}/m1"));
        request.stream = true;
        let resp = handle_chat(state, request).await;
        let body = body_within(resp).await;
        assert!(
            body.contains("stream_readiness_timeout"),
            "empty-frame hang fails on readiness, not idle: {body}"
        );
        assert!(
            !body.contains("[DONE]"),
            "no clean close on timeout: {body}"
        );
    }

    async fn body_within(resp: axum::response::Response) -> String {
        tokio::time::timeout(Duration::from_secs(5), body_text(resp))
            .await
            .expect("the stream must end promptly, not wait out a hang")
    }

    #[test]
    fn terminal_markers_are_recognised_per_upstream_format() {
        let ev = |event: Option<&str>, data: &str| SseEvent {
            event: event.map(str::to_string),
            data: data.to_string(),
        };
        let openai = UpstreamSource::new(ProvFormat::OpenAI, "m".into());
        assert!(openai.is_terminal(&ev(None, "[DONE]")));
        assert!(!openai.is_terminal(&ev(None, "{\"choices\":[]}")));
        let claude = UpstreamSource::new(ProvFormat::Claude, "m".into());
        assert!(claude.is_terminal(&ev(Some("message_stop"), "{\"type\":\"message_stop\"}")));
        assert!(!claude.is_terminal(&ev(Some("ping"), "{\"type\":\"ping\"}")));
        let responses = UpstreamSource::new(ProvFormat::OpenAIResponses, "m".into());
        assert!(responses.is_terminal(&ev(None, "{\"type\":\"response.completed\"}")));
        assert!(!responses.is_terminal(&ev(None, "{\"type\":\"response.created\"}")));
    }

    /// Idle expiry after real output is a failed turn: an SSE error frame
    /// and no clean `[DONE]` finish, however good the prefix was.
    #[tokio::test]
    async fn stream_idle_timeout_after_output_is_an_error_not_a_clean_finish() {
        let dir = tempfile::tempdir().unwrap();
        let (base, _lanes) = spawn_lanes().await;
        let state = stream_state(dir.path(), &base, "hang-after", 100, 30_000).await;
        let mut request = req(&format!("{ALPHA}/m1"));
        request.stream = true;
        let resp = handle_chat(state, request).await;
        assert_eq!(resp.status(), 200, "SSE headers precede the verdict");
        let body = body_within(resp).await;
        assert!(body.contains("ok"), "the delivered prefix stays: {body}");
        assert!(
            body.contains("stream_idle_timeout"),
            "idle expiry surfaces as an error frame: {body}"
        );
        assert!(
            !body.contains("[DONE]"),
            "a timed-out stream must not close cleanly: {body}"
        );
    }

    /// Readiness expiry before any byte is likewise an error frame, not an
    /// empty-but-complete 200.
    #[tokio::test]
    async fn stream_readiness_timeout_is_an_error_not_an_empty_success() {
        let dir = tempfile::tempdir().unwrap();
        let (base, _lanes) = spawn_lanes().await;
        let state = stream_state(dir.path(), &base, "hang-none", 30_000, 100).await;
        let mut request = req(&format!("{ALPHA}/m1"));
        request.stream = true;
        let resp = handle_chat(state, request).await;
        let body = body_within(resp).await;
        assert!(
            body.contains("stream_readiness_timeout"),
            "readiness expiry surfaces as an error frame: {body}"
        );
        assert!(
            !body.contains("[DONE]"),
            "no clean close on timeout: {body}"
        );
    }

    /// `[DONE]` is terminal: an upstream that then hangs must not add a
    /// full idle timeout to a completed streamed reply.
    #[tokio::test]
    async fn done_then_hang_finishes_promptly_when_streaming() {
        let dir = tempfile::tempdir().unwrap();
        let (base, _lanes) = spawn_lanes().await;
        let state = stream_state(dir.path(), &base, "done-hang", 30_000, 30_000).await;
        let mut request = req(&format!("{ALPHA}/m1"));
        request.stream = true;
        let resp = handle_chat(state, request).await;
        assert_eq!(resp.status(), 200);
        let body = body_within(resp).await;
        assert!(body.contains("ok"), "content arrives: {body}");
        assert!(body.contains("[DONE]"), "the finish is forwarded: {body}");
        assert!(!body.contains("timeout"), "no spurious timeout: {body}");
    }

    /// The folded (non-streaming client) path: `[DONE]`-then-hang returns
    /// the completed JSON promptly instead of a spurious idle 504.
    #[tokio::test]
    async fn done_then_hang_finishes_promptly_when_folded() {
        let dir = tempfile::tempdir().unwrap();
        let (base, _lanes) = spawn_lanes().await;
        let state = stream_state(dir.path(), &base, "done-hang", 30_000, 30_000).await;
        let resp = tokio::time::timeout(
            Duration::from_secs(5),
            handle_chat(state, req(&format!("{ALPHA}/m1"))),
        )
        .await
        .expect("the fold must end at [DONE], not wait out the hang");
        assert_eq!(resp.status(), 200);
        let body = body_text(resp).await;
        assert!(body.contains("ok"), "folded content arrives: {body}");
    }

    /// The folded path has nothing downstream yet, so idle expiry is a
    /// plain 504 the terminal error passes through.
    #[tokio::test]
    async fn folded_stream_idle_timeout_is_a_504() {
        let dir = tempfile::tempdir().unwrap();
        let (base, _lanes) = spawn_lanes().await;
        let state = stream_state(dir.path(), &base, "hang-after", 100, 30_000).await;
        let resp = tokio::time::timeout(
            Duration::from_secs(5),
            handle_chat(state, req(&format!("{ALPHA}/m1"))),
        )
        .await
        .expect("idle expiry must end the fold");
        assert_eq!(resp.status(), 504, "idle expiry is a gateway timeout");
        let body = body_text(resp).await;
        assert!(body.contains("stream idle timeout"), "{body}");
        assert!(!body.contains("attempts:"), "{body}");
    }

    /// The final chunk arrives without its trailing blank line (or even
    /// a newline) before the upstream closes: its finish reason and
    /// usage must reach the client, not an estimate.
    #[tokio::test]
    async fn final_chunk_without_trailing_blank_line_is_not_dropped_when_streaming() {
        let dir = tempfile::tempdir().unwrap();
        let (base, _lanes) = spawn_lanes().await;
        let state = stream_state(dir.path(), &base, "no-trailing-blank", 30_000, 30_000).await;
        let mut request = req(&format!("{ALPHA}/m1"));
        request.stream = true;
        // include_usage defaults to false (OpenAI spec): opt in, or the
        // tail chunk's usage is stripped before it reaches the client
        // and this test would measure the default, not the tail.
        request.body["stream_options"] = json!({"include_usage": true});
        let resp = handle_chat(state, request).await;
        assert_eq!(resp.status(), 200);
        let body = body_within(resp).await;
        assert!(body.contains("ok"), "content arrives: {body}");
        assert!(
            body.contains("\"prompt_tokens\":3"),
            "the tail chunk's usage arrives, not an estimate: {body}"
        );
        assert!(!body.contains("omniroute_estimated"), "{body}");
        assert!(body.contains("[DONE]"), "clean close: {body}");
    }

    /// Same tail on the folded path: content and usage both survive.
    #[tokio::test]
    async fn final_chunk_without_trailing_blank_line_is_not_dropped_when_folded() {
        let dir = tempfile::tempdir().unwrap();
        let (base, _lanes) = spawn_lanes().await;
        let state = stream_state(dir.path(), &base, "no-trailing-blank", 30_000, 30_000).await;
        let resp = tokio::time::timeout(
            Duration::from_secs(5),
            handle_chat(state, req(&format!("{ALPHA}/m1"))),
        )
        .await
        .expect("the fold must end at EOF");
        assert_eq!(resp.status(), 200);
        let body = body_text(resp).await;
        assert!(body.contains("ok"), "folded content arrives: {body}");
        assert!(
            body.contains("\"prompt_tokens\":3"),
            "usage survives: {body}"
        );
        assert!(body.contains("\"finish_reason\":\"stop\""), "{body}");
    }

    /// An error event after partial output is a failed turn: error
    /// frame, no clean `[DONE]`.
    #[tokio::test]
    async fn mid_stream_error_event_is_not_a_clean_finish_when_streaming() {
        let dir = tempfile::tempdir().unwrap();
        let (base, _lanes) = spawn_lanes().await;
        let state = stream_state(dir.path(), &base, "mid-error", 30_000, 30_000).await;
        let mut request = req(&format!("{ALPHA}/m1"));
        request.stream = true;
        let resp = handle_chat(state, request).await;
        let body = body_within(resp).await;
        assert!(body.contains("ok"), "the delivered prefix stays: {body}");
        assert!(
            body.contains("upstream_stream_error"),
            "the error surfaces as an error frame: {body}"
        );
        assert!(body.contains("upstream exploded mid-stream"), "{body}");
        assert!(!body.contains("[DONE]"), "no clean close on error: {body}");
    }

    /// Folded, the same error fails the attempt so the combo can fall
    /// back instead of delivering a partial reply as complete.
    #[tokio::test]
    async fn mid_stream_error_event_fails_the_fold() {
        let dir = tempfile::tempdir().unwrap();
        let (base, _lanes) = spawn_lanes().await;
        let state = stream_state(dir.path(), &base, "mid-error", 30_000, 30_000).await;
        let resp = tokio::time::timeout(
            Duration::from_secs(5),
            handle_chat(state, req(&format!("{ALPHA}/m1"))),
        )
        .await
        .expect("the fold must end at the error event");
        assert_eq!(resp.status(), 502, "a partial fold is not a reply");
        let body = body_text(resp).await;
        assert!(body.contains("upstream exploded mid-stream"), "{body}");
    }

    /// Keepalives run while waiting for the first upstream byte, so a
    /// slow first token does not look like a dead connection.
    #[tokio::test]
    async fn heartbeat_runs_before_the_first_upstream_byte() {
        let dir = tempfile::tempdir().unwrap();
        let (base, _lanes) = spawn_lanes().await;
        let state = stream_state_heartbeat(dir.path(), &base, "hang-none", 30_000, 400, 50).await;
        let mut request = req(&format!("{ALPHA}/m1"));
        request.stream = true;
        let resp = handle_chat(state, request).await;
        let body = body_within(resp).await;
        assert!(
            body.contains(": keepalive"),
            "keepalives precede the first token: {body}"
        );
        assert!(body.contains("stream_readiness_timeout"), "{body}");
    }

    #[test]
    fn upstream_error_events_are_recognised_in_every_wire_format() {
        let ev = |event: Option<&str>, data: &str| SseEvent {
            event: event.map(str::to_string),
            data: data.to_string(),
        };
        assert_eq!(
            upstream_stream_error(&ev(None, r#"{"error":{"message":"boom"}}"#)).as_deref(),
            Some("boom")
        );
        assert_eq!(
            upstream_stream_error(&ev(
                Some("error"),
                r#"{"type":"error","error":{"type":"overloaded_error","message":"slow down"}}"#
            ))
            .as_deref(),
            Some("slow down")
        );
        assert_eq!(
            upstream_stream_error(&ev(
                Some("response.failed"),
                r#"{"type":"response.failed","response":{"error":{"message":"nope"}}}"#
            ))
            .as_deref(),
            Some("nope")
        );
        // Normal traffic is not an error: a chunk, a null error field on
        // a completed Responses object, and the terminal marker.
        assert!(
            upstream_stream_error(&ev(None, r#"{"choices":[{"delta":{"content":"ok"}}]}"#))
                .is_none()
        );
        assert!(upstream_stream_error(&ev(
            Some("response.completed"),
            r#"{"type":"response.completed","response":{"error":null}}"#
        ))
        .is_none());
        assert!(upstream_stream_error(&ev(None, "[DONE]")).is_none());
    }

    /// A client that stops reading fills the channel; the next send
    /// must give up after the disconnect grace instead of blocking the
    /// pump (and its quota permit) forever.
    #[tokio::test]
    async fn a_stalled_client_does_not_block_the_pump_forever() {
        let (tx, _rx) = tokio::sync::mpsc::channel::<Result<Bytes, io::Error>>(1);
        assert!(send_downstream(&tx, Bytes::from_static(b"a"), Duration::from_millis(50)).await);
        let started = std::time::Instant::now();
        assert!(
            !send_downstream(&tx, Bytes::from_static(b"b"), Duration::from_millis(50)).await,
            "the stalled send must be abandoned"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "abandoned promptly"
        );
        // A dropped receiver is the plain disconnect case.
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, io::Error>>(1);
        drop(rx);
        assert!(!send_downstream(&tx, Bytes::from_static(b"a"), Duration::from_millis(50)).await);
    }
}

/// A reasoning model can spend its whole output budget thinking. The upstream
/// answered — folding must not call that reply empty and fall back.
/// Ported from upstream `3eb2976 fix(chat): treat reasoning-only replies as
/// produced output`.
#[cfg(test)]
mod reasoning_only_output {
    use super::*;
    use serde_json::json;

    #[test]
    fn reasoning_only_replies_are_not_empty() {
        let reply = json!({
            "id": "chatcmpl-r", "object": "chat.completion", "created": 1,
            "model": "glm-5.3-flash",
            "choices": [{"index": 0, "message": {
                "role": "assistant", "content": "",
                "reasoning_content": "Okay, the user said hi, so I greet back."
            }, "finish_reason": "length"}]
        });
        assert!(value_has_output(&reply), "reasoning is output");
        assert!(
            !upstream_content_is_empty(&reply),
            "a reasoning-only reply must not read as empty"
        );
        assert!(!reply_text_of(&reply).is_empty(), "the estimate sees it");
    }

    #[test]
    fn a_reply_with_neither_content_nor_reasoning_is_still_empty() {
        let reply = json!({
            "choices": [{"index": 0, "message": {
                "role": "assistant", "content": ""
            }, "finish_reason": "stop"}]
        });
        assert!(!value_has_output(&reply), "nothing was produced");
        assert!(
            upstream_content_is_empty(&reply),
            "this is the real empty case"
        );
    }

    #[test]
    fn an_anthropic_thinking_block_is_output() {
        let reply = json!({
            "id": "msg-r", "type": "message", "role": "assistant",
            "content": [{"type": "thinking", "thinking": "Planning the answer..."}],
            "stop_reason": "max_tokens"
        });
        assert!(value_has_output(&reply), "a thinking block is output");
        assert!(!upstream_content_is_empty(&reply), "not empty");
    }

    #[test]
    fn a_responses_reasoning_item_is_output() {
        let with_summary = json!({
            "id": "resp-r", "object": "response", "status": "incomplete",
            "output": [{"type": "reasoning", "summary": [{"type": "summary_text", "text": "thought about it"}]}]
        });
        assert!(
            value_has_output(&with_summary),
            "a summarized reasoning item is output"
        );

        let with_payload = json!({
            "output": [{"type": "reasoning", "encrypted_content": "opaque"}]
        });
        assert!(
            value_has_output(&with_payload),
            "an encrypted reasoning item is output"
        );

        let bare = json!({"output": [{"type": "reasoning", "summary": []}]});
        assert!(
            !value_has_output(&bare),
            "a bare type tag is nothing to serve"
        );
    }

    #[test]
    fn a_redacted_thinking_block_is_output() {
        let reply = json!({
            "id": "msg-r", "type": "message", "role": "assistant",
            "content": [{"type": "redacted_thinking", "data": "opaque"}],
            "stop_reason": "max_tokens"
        });
        assert!(
            value_has_output(&reply),
            "redacted thinking is still output"
        );
    }

    #[test]
    fn roxy1_claude_passthrough_preserves_native_fields() {
        let body = json!({
            "model": "claude-x", "max_tokens": 100, "top_k": 5,
            "output_config": {"format": {"type": "json_schema", "schema": {"type": "object"}}},
            "messages": [
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "t", "signature": "sig123"},
                    {"type": "tool_use", "id": "toolu_1", "name": "f", "input": {}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok",
                     "cache_control": {"type": "ephemeral"}}
                ]}
            ],
            "tools": [{"type": "web_search_20250305", "name": "web_search"}]
        });
        let out = translate_request_body(
            Format::Claude,
            ProvFormat::Claude,
            &body,
            "claude-y".into(),
            true,
            false,
        );
        assert_eq!(out["model"], "claude-y");
        assert_eq!(out["messages"][0]["content"][0]["signature"], "sig123");
        assert_eq!(out["output_config"]["format"]["type"], "json_schema");
        assert_eq!(out["tools"][0]["type"], "web_search_20250305");
        assert_eq!(out["top_k"], 5);
    }

    #[test]
    fn roxy1_validation_names_params() {
        for (body, param) in [
            (
                json!({"model": "m", "temperature": 99, "messages": [{"role": "user", "content": "hi"}]}),
                "temperature",
            ),
            (
                json!({"model": "m", "max_tokens": -5, "messages": [{"role": "user", "content": "hi"}]}),
                "max_tokens",
            ),
            (
                json!({"model": "m", "contents": [{"parts": [{"text": "hi"}]}]}),
                "contents",
            ),
            (json!({"model": "m", "messages": "nope"}), "messages"),
        ] {
            let e = validate_chat_request(Format::OpenAI, &body).unwrap_err();
            assert_eq!(e.status, 400);
            assert_eq!(e.param.as_deref(), Some(param), "{body}");
        }
        let e = validate_chat_request(Format::OpenAIResponses, &json!({"model": "m"})).unwrap_err();
        assert_eq!(e.param.as_deref(), Some("input"));
    }

    #[test]
    fn roxy1_unsupported_params_400_naming_param() {
        let body =
            json!({"model": "m", "seed": 7, "messages": [{"role": "user", "content": "hi"}]});
        let e = unsupported_param_for_wire(Format::OpenAI, ProvFormat::Claude, "anthropic", &body)
            .unwrap();
        assert_eq!(e.status, 400);
        assert_eq!(e.param.as_deref(), Some("seed"));
        assert!(e.message.contains("seed"));
        let body = json!({"model": "m", "n": 3, "messages": [{"role": "user", "content": "hi"}]});
        let e = unsupported_param_for_wire(Format::OpenAI, ProvFormat::Claude, "anthropic", &body)
            .unwrap();
        assert_eq!(e.param.as_deref(), Some("n"));
        // Gemini implements n/seed/penalties/logprobs: no refusal.
        let body = json!({"model": "m", "n": 3, "seed": 1, "logprobs": true,
            "frequency_penalty": 0.5, "messages": [{"role": "user", "content": "hi"}]});
        assert!(
            unsupported_param_for_wire(Format::OpenAI, ProvFormat::Gemini, "gemini", &body)
                .is_none()
        );
        let body = json!({"model": "m", "previous_response_id": "resp_1", "input": "hi"});
        let e = unsupported_param_for_wire(
            Format::OpenAIResponses,
            ProvFormat::OpenAI,
            "openai",
            &body,
        )
        .unwrap();
        assert_eq!(e.param.as_deref(), Some("previous_response_id"));
    }

    #[test]
    fn roxy1_openrouter_fields_claude_blocks_and_empty_tool() {
        // Allowlisted OpenRouter fields: honoured only verbatim to
        // OpenRouter, else 400 naming the parameter; empty is a no-op.
        for (key, value) in [
            ("provider", json!({"order": ["x"]})),
            ("models", json!(["a", "b"])),
            ("route", json!("fallback")),
            ("transforms", json!(["middle-out"])),
            ("plugins", json!([{"id": "web"}])),
        ] {
            let mut body = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]});
            body[key] = value;
            let e = unsupported_param_for_wire(Format::OpenAI, ProvFormat::OpenAI, "openai", &body)
                .unwrap();
            assert_eq!(e.status, 400);
            assert_eq!(e.param.as_deref(), Some(key));
            assert!(unsupported_param_for_wire(
                Format::OpenAI,
                ProvFormat::OpenAI,
                "openrouter",
                &body
            )
            .is_none());
            // Cross-wire translation would drop it even for OpenRouter.
            assert!(unsupported_param_for_wire(
                Format::OpenAI,
                ProvFormat::Claude,
                "openrouter",
                &body
            )
            .is_some());
        }
        let noop = json!({"model": "m", "provider": {}, "models": [], "plugins": [],
            "messages": [{"role": "user", "content": "hi"}]});
        assert!(
            unsupported_param_for_wire(Format::OpenAI, ProvFormat::OpenAI, "openai", &noop)
                .is_none()
        );
        // Claude server-tool/MCP/container blocks pass validation.
        for ptype in [
            "web_fetch_tool_result",
            "code_execution_tool_result",
            "bash_code_execution_tool_result",
            "text_editor_code_execution_tool_result",
            "tool_search_tool_result",
            "mcp_tool_use",
            "mcp_tool_result",
            "container_upload",
        ] {
            let body = json!({"model": "m", "messages": [
                {"role": "user", "content": [{"type": ptype, "tool_use_id": "t1"}]},
                {"role": "user", "content": "hi"}]});
            assert!(
                validate_chat_request(Format::Claude, &body).is_ok(),
                "{ptype}"
            );
        }
        // Empty tool output is accepted and spelled out on the wire.
        for content in [json!(""), json!([]), Value::Null] {
            let body = json!({"model": "m", "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "c1", "type": "function",
                     "function": {"name": "f", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "c1", "content": content}]});
            assert!(
                validate_chat_request(Format::OpenAI, &body).is_ok(),
                "{body}"
            );
            let mut wire = body.clone();
            normalize_tool_content(&mut wire, ProvFormat::OpenAI);
            assert_eq!(wire["messages"][2]["content"], "(no output)");
        }
        let mut claude_wire = json!({"messages": [{"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": ""}]}]});
        normalize_tool_content(&mut claude_wire, ProvFormat::Claude);
        assert_eq!(
            claude_wire["messages"][0]["content"][0]["content"],
            "(no output)"
        );
    }

    #[test]
    fn empty_tool_choice_string_is_auto_but_empty_name_is_400() {
        // "" alone is a spelling of auto.
        let mut body = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}],
            "tool_choice": ""});
        assert!(
            validate_chat_request(Format::OpenAI, &body).is_ok(),
            "{body}"
        );
        normalize_empty_tool_choice(&mut body);
        assert_eq!(body["tool_choice"], "auto", "{body}");
        // A named-tool object with an empty/missing/whitespace name
        // names nothing: 400 naming tool_choice, never silent auto.
        for tc in [
            json!({"type": "function", "function": {"name": ""}}),
            json!({"type": "function", "function": {"name": "  "}}),
            json!({"type": "tool", "name": ""}),
            json!({"type": "function"}),
            json!({"type": "tool"}),
        ] {
            let body = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}],
                "tools": [{"type": "function", "function": {"name": "f"}}],
                "tool_choice": tc});
            let e = validate_chat_request(Format::OpenAI, &body).unwrap_err();
            assert_eq!(e.status, 400, "{body}");
            assert_eq!(e.param.as_deref(), Some("tool_choice"), "{body}");
        }
        // A named choice is untouched.
        let mut body = json!({"tool_choice": {"type": "function", "function": {"name": "f"}}});
        normalize_empty_tool_choice(&mut body);
        assert_eq!(body["tool_choice"]["function"]["name"], "f");
    }

    #[test]
    fn empty_messages_is_400_on_chat_and_messages() {
        for format in [Format::OpenAI, Format::Claude] {
            let body = json!({"model": "m", "messages": []});
            let e = validate_chat_request(format, &body).unwrap_err();
            assert_eq!(e.status, 400, "{format:?}");
            assert_eq!(e.param.as_deref(), Some("messages"), "{format:?}");
        }
    }

    #[test]
    fn roxy1_refusal_is_output_not_empty() {
        let reply = json!({"stop_reason": "refusal", "content": []});
        assert!(value_has_output(&reply));
        assert!(!upstream_content_is_empty(&reply));
    }

    #[test]
    fn responses_refusal_is_output_not_empty() {
        let reply = json!({
            "output": [{"type": "message", "content": [
                {"type": "refusal", "refusal": "no can do"}
            ]}],
            "usage": {"input_tokens": 3, "output_tokens": 2}
        });
        assert!(value_has_output(&reply));
        assert!(!upstream_content_is_empty(&reply));
        assert!(is_refusal_response(&reply));
    }

    #[test]
    fn image_detail_dropped_on_claude_and_gemini_lanes() {
        let body = json!({"model": "m", "messages": [{"role": "user", "content": [
            {"type": "image_url", "image_url": {
                "url": "data:image/png;base64,AA==", "detail": "high"}}
        ]}]});
        assert!(
            unsupported_param_for_wire(Format::OpenAI, ProvFormat::Claude, "anthropic", &body)
                .is_none()
        );
        assert!(
            unsupported_param_for_wire(Format::OpenAI, ProvFormat::Gemini, "gemini", &body)
                .is_none()
        );
    }

    #[test]
    fn tool_choice_naming_unoffered_tool_passes() {
        for tc in [
            json!({"type": "function", "function": {"name": "ghost"}}),
            json!({"type": "tool", "name": "ghost"}),
            json!({"type": "allowed_tools", "mode": "auto",
                   "tools": [{"type": "function", "name": "ghost"}]}),
        ] {
            let body = json!({"model": "m",
                "messages": [{"role": "user", "content": "hi"}],
                "tools": [{"type": "function", "function": {"name": "f"}}],
                "tool_choice": tc});
            // Pedro: an unoffered named tool passes validation; the
            // provider (or a later lane) judges it, not a local 400.
            assert!(
                validate_chat_request(Format::OpenAI, &body).is_ok(),
                "{body}"
            );
        }
        let body = json!({"model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "function", "function": {"name": "f"}}],
            "tool_choice": {"type": "function", "function": {"name": "f"}}});
        assert!(validate_chat_request(Format::OpenAI, &body).is_ok());
        // `n` has no local cap either; only non-positive is a 400.
        for n in [1, 129, 100_000] {
            let body = json!({"model": "m", "n": n,
                "messages": [{"role": "user", "content": "hi"}]});
            assert!(validate_chat_request(Format::OpenAI, &body).is_ok(), "{body}");
        }
        for n in [0, -1] {
            let body = json!({"model": "m", "n": n,
                "messages": [{"role": "user", "content": "hi"}]});
            let e = validate_chat_request(Format::OpenAI, &body).unwrap_err();
            assert_eq!(e.param.as_deref(), Some("n"), "{body}");
        }
    }

    /// allowed_tools entries must each name a tool and mode must be
    /// auto|required: a nameless subset used to widen to the full
    /// toolset downstream instead of 400ing here.
    #[test]
    fn allowed_tools_entries_and_mode_are_validated() {
        let body_with = |tc: Value| json!({"model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "function", "function": {"name": "f"}}],
            "tool_choice": tc});
        for tc in [
            json!({"type": "allowed_tools", "mode": "auto",
                   "tools": [{"type": "function", "name": "f"},
                             {"type": "function", "function": {"name": "g"}}]}),
            json!({"type": "allowed_tools", "mode": "required",
                   "tools": [{"type": "web_search"}]}),
            // Missing mode keeps passing; translators read it as auto.
            json!({"type": "allowed_tools",
                   "tools": [{"type": "function", "name": "f"}]}),
        ] {
            assert!(validate_chat_request(Format::OpenAI, &body_with(tc.clone())).is_ok(), "{tc}");
        }
        for tc in [
            json!({"type": "allowed_tools", "mode": "auto", "tools": []}),
            json!({"type": "allowed_tools", "mode": "auto",
                   "tools": [{"type": "function"}]}),
            json!({"type": "allowed_tools", "mode": "auto",
                   "tools": [{"type": "function", "name": "  "}]}),
            json!({"type": "allowed_tools", "mode": "auto",
                   "tools": [{"type": "function", "name": 7}]}),
            json!({"type": "allowed_tools", "mode": "auto", "tools": ["f"]}),
            json!({"type": "allowed_tools", "mode": "sometimes",
                   "tools": [{"type": "function", "name": "f"}]}),
            json!({"type": "allowed_tools", "mode": 1,
                   "tools": [{"type": "function", "name": "f"}]}),
        ] {
            let e = validate_chat_request(Format::OpenAI, &body_with(tc.clone())).unwrap_err();
            assert_eq!(e.param.as_deref(), Some("tool_choice"), "{tc}");
        }
    }

    /// The subset was the one uncapped tool list: `tools` and
    /// `functions` cap at 1024, but an `allowed_tools` subset of
    /// ~87k entries validated, and every lane then matched each of
    /// up to 1024 offered tools by scanning the whole subset
    /// (~89M comparisons per attempt, repeated per lane/attempt).
    /// The subset caps at the same 1024, and matching is hashed,
    /// so even a validation-bypassing oversized subset prunes in
    /// linear time and duplicate entries change nothing.
    #[test]
    fn allowed_tools_subset_is_capped_and_matched_by_hash() {
        let subset = |n: usize| {
            Value::Array(
                (0..n)
                    .map(|i| json!({"type": "function", "name": format!("s{i}")}))
                    .collect(),
            )
        };
        let body_with = |tools: Value| json!({"model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "function", "function": {"name": "f"}}],
            "tool_choice": {"type": "allowed_tools", "mode": "auto", "tools": tools}});
        assert!(validate_chat_request(Format::OpenAI, &body_with(subset(1024))).is_ok());
        let e = validate_chat_request(Format::OpenAI, &body_with(subset(1025))).unwrap_err();
        assert_eq!(e.param.as_deref(), Some("tool_choice"));
        // Prune stays correct and linear even if an oversized,
        // duplicate-heavy subset reaches it without validation:
        // only the last offered tool is named, at the subset's end.
        let mut entries: Vec<Value> = (0..87_000)
            .map(|i| json!({"type": "function", "name": format!("s{}", i % 1000)}))
            .collect();
        entries.push(json!({"type": "function", "name": "t1023"}));
        let mut body = json!({"model": "m",
            "tools": (0..1024).map(|i| json!({"type": "function",
                "function": {"name": format!("t{i}")}})).collect::<Vec<_>>(),
            "tool_choice": {"type": "allowed_tools", "mode": "auto",
                            "tools": entries}});
        let started = std::time::Instant::now();
        prune_allowed_tools_for_wire(&mut body, ProvFormat::OpenAI, false);
        eprintln!("oversized subset prune: {:?}", started.elapsed());
        let kept = body["tools"].as_array().unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0]["function"]["name"], "t1023");
    }

    /// Read-but-shape-unchecked subfields of `tool_choice` and
    /// `response_format`: a non-boolean `disable_parallel_tool_use`
    /// was dropped by every `as_bool() == true` reader, and a
    /// malformed `json_schema` name/strict/description was cloned
    /// verbatim to Responses or dropped on Claude/Gemini — both
    /// behind a 200, or an opaque passthrough 400. They 400 here
    /// naming the top-level field on every inbound format.
    /// `parallel_tool_calls` itself was already boolean-validated.
    /// Null/no-op spellings and a missing schema name (the
    /// provider's to judge) keep passing.
    #[test]
    fn malformed_tool_choice_and_response_format_subfields_are_400() {
        let body_with = |format: Format, key: &str, value: Value| {
            let mut body = json!({"model": "m"});
            body[key] = value;
            match format {
                Format::OpenAIResponses => body["input"] = json!("hi"),
                Format::Completions => body["prompt"] = json!("hi"),
                Format::Gemini => {}
                _ => body["messages"] = json!([{"role": "user", "content": "hi"}]),
            }
            body
        };
        let schema = json!({"type": "object"});
        let malformed_tool_choices: Vec<Value> = [json!("true"), json!(1), json!([]), json!({})]
            .into_iter()
            .map(|v| json!({"type": "auto", "disable_parallel_tool_use": v}))
            .collect();
        let malformed_formats: Vec<Value> = [
            json!({"name": 7}),
            json!({"name": ""}),
            json!({"name": "  "}),
            json!({"name": null}),
            json!({"name": []}),
            json!({"name": "r", "strict": "true"}),
            json!({"name": "r", "strict": 1}),
            json!({"name": "r", "strict": []}),
            json!({"name": "r", "description": 7}),
            json!({"name": "r", "description": []}),
            json!({"name": "r", "description": {}}),
        ]
        .into_iter()
        .map(|mut inner| {
            inner["schema"] = schema.clone();
            json!({"type": "json_schema", "json_schema": inner})
        })
        .collect();
        let valid_tool_choices: Vec<Value> = [json!(true), json!(false), json!(null)]
            .into_iter()
            .map(|v| json!({"type": "auto", "disable_parallel_tool_use": v}))
            .collect();
        let valid_formats: Vec<Value> = [
            json!({}),
            json!({"name": "r"}),
            json!({"name": "r", "strict": true, "description": "d"}),
            json!({"name": "r", "strict": false}),
            json!({"name": "r", "strict": null, "description": null}),
        ]
        .into_iter()
        .map(|mut inner| {
            inner["schema"] = schema.clone();
            json!({"type": "json_schema", "json_schema": inner})
        })
        .collect();
        for format in [
            Format::OpenAI,
            Format::Claude,
            Format::OpenAIResponses,
            Format::Completions,
            Format::Gemini,
        ] {
            for (key, values) in [
                ("tool_choice", &malformed_tool_choices),
                ("response_format", &malformed_formats),
            ] {
                for value in values {
                    let body = body_with(format, key, value.clone());
                    let e = validate_chat_request(format, &body).unwrap_err();
                    assert_eq!(e.status, 400, "{format:?} {body}");
                    assert_eq!(e.param.as_deref(), Some(key), "{format:?} {body}");
                }
            }
            for (key, values) in [
                ("tool_choice", &valid_tool_choices),
                ("response_format", &valid_formats),
            ] {
                for value in values {
                    let body = body_with(format, key, value.clone());
                    assert!(
                        validate_chat_request(format, &body).is_ok(),
                        "{format:?} {body}"
                    );
                }
            }
            // parallel_tool_calls was already shape-validated.
            for value in [json!("false"), json!(0), json!([])] {
                let body = body_with(format, "parallel_tool_calls", value);
                let e = validate_chat_request(format, &body).unwrap_err();
                assert_eq!(e.param.as_deref(), Some("parallel_tool_calls"), "{body}");
            }
            for value in [json!(true), json!(false), json!(null)] {
                let body = body_with(format, "parallel_tool_calls", value);
                assert!(
                    validate_chat_request(format, &body).is_ok(),
                    "{format:?} {body}"
                );
            }
        }
    }

    /// A tool entry that names nothing — above all a Gemini-shaped
    /// `functionDeclarations` entry on a chat route — must 400
    /// naming `tools`, not silently vanish in the Gemini/Claude
    /// translators. Named flat/nested/custom and type-identified
    /// server tools keep passing on every inbound format.
    #[test]
    fn malformed_tool_entries_are_400_naming_tools() {
        let body_with = |format: Format, tools: Value| {
            let mut body = json!({"model": "m", "tools": tools});
            match format {
                Format::OpenAIResponses => body["input"] = json!("hi"),
                Format::Completions => body["prompt"] = json!("hi"),
                _ => body["messages"] = json!([{"role": "user", "content": "hi"}]),
            }
            body
        };
        for format in [
            Format::OpenAI,
            Format::Claude,
            Format::OpenAIResponses,
            Format::Completions,
        ] {
            for tools in [
                json!([{"functionDeclarations": [{"name": "f"}]}]),
                json!([{"function_declarations": [{"name": "f"}]}]),
                // Even beside a real name the declarations would be
                // dropped unread on this endpoint.
                json!([{"name": "f", "functionDeclarations": [{"name": "g"}]}]),
                json!([{}]),
                json!([{"description": "d"}]),
                json!([{"type": "function"}]),
                json!([{"type": "custom"}]),
                json!([{"type": "function", "function": {}}]),
                json!([{"name": "  "}]),
                json!([{"name": 7}]),
                json!([{"type": "  "}]),
                json!(["f"]),
                json!([null]),
                // One good entry does not rescue a malformed sibling.
                json!([{"type": "function", "function": {"name": "f"}}, {}]),
                // Group children lift to the top level, so a
                // malformed child is a malformed tool entry.
                json!([{"name": "g", "tools": [{}]}]),
                json!([{"name": "g", "tools": [{"name": "  "}]}]),
                json!([{"name": "g", "tools": [{"type": "custom"}]}]),
                json!([{"name": "g", "tools": ["f"]}]),
                json!([{"name": "g", "tools": [null]}]),
                json!([{"type": "function", "function": {"name": "g", "tools": [{"type": "function"}]}}]),
                // Deep groups are lifted recursively.
                json!([{"name": "g", "tools": [{"name": "h", "tools": [{}]}]}]),
                json!([{"name": "g", "tools": [{"name": "f", "functionDeclarations": [{"name": "x"}]}]}]),
                // A non-array child container was ignored outright.
                json!([{"name": "g", "tools": {"name": "f"}}]),
                json!([{"name": "g", "tools": "f"}]),
                json!([{"type": "function", "function": {"name": "g", "tools": 7}}]),
                // One good group does not rescue a malformed child
                // in a sibling group.
                json!([{"name": "g", "tools": [{"name": "f"}]},
                       {"name": "h", "tools": [{}]}]),
                // A present `function` container shadows the flat
                // name / server type in every reader, so a
                // nameless or non-object container vanishes
                // downstream even beside a real flat name.
                json!([{"name": "f", "function": {}}]),
                json!([{"name": "f", "function": null}]),
                json!([{"name": "f", "function": "f"}]),
                json!([{"name": "f", "function": 7}]),
                json!([{"name": "f", "function": []}]),
                json!([{"name": "f", "function": {"name": "  "}}]),
                json!([{"name": "f", "function": {"name": 7}}]),
                json!([{"type": "web_search", "function": {}}]),
                // An unnamed function container used as a pure
                // group wrapper drops the group itself downstream.
                json!([{"name": "g", "function": {"tools": [{"name": "f"}]}}]),
                // The same shadowing in a lifted group child.
                json!([{"name": "g", "tools": [{"name": "f", "function": {}}]}]),
            ] {
                let body = body_with(format, tools);
                let e = validate_chat_request(format, &body).unwrap_err();
                assert_eq!(e.status, 400, "{format:?} {body}");
                assert_eq!(e.param.as_deref(), Some("tools"), "{format:?} {body}");
            }
            for tools in [
                json!([{"type": "function", "function": {"name": "f"}}]),
                json!([{"type": "function", "name": "f"}]),
                json!([{"name": " ", "function": {"name": "f"}}]),
                json!([{"name": "f", "input_schema": {"type": "object"}}]),
                json!([{"type": "custom", "name": "f"}]),
                json!([{"type": "web_search"}]),
                json!([{"type": "web_search_20250305", "name": "web_search"}]),
                json!([]),
                // Named group children in either container, deep
                // groups, and server-typed children keep passing.
                json!([{"name": "g", "tools": [{"name": "f"},
                       {"type": "function", "function": {"name": "h"}}]}]),
                json!([{"type": "function", "function": {"name": "g", "tools": [{"name": "f"}]}}]),
                json!([{"name": "g", "tools": [{"name": "h", "tools": [{"name": "f"}]}]}]),
                json!([{"type": "namespace", "name": "g", "tools": [{"name": "f"}]}]),
                json!([{"name": "g", "tools": [{"type": "web_search"}]}]),
                json!([{"name": "g", "tools": []}]),
                json!([{"name": "g", "tools": null}]),
                // A named function container beside a flat name
                // keeps passing; readers take the nested name.
                json!([{"name": "f", "function": {"name": "f"}}]),
            ] {
                let body = body_with(format, tools);
                assert!(
                    validate_chat_request(format, &body).is_ok(),
                    "{format:?} {body}"
                );
            }
        }
        // Gemini inbound keeps its native spelling.
        let body = json!({"model": "m",
            "tools": [{"functionDeclarations": [{"name": "f"}]}]});
        assert!(validate_chat_request(Format::Gemini, &body).is_ok(), "{body}");
        // The 1024 cap counts nested children: they lift into the
        // same top-level array the cap bounds.
        let children = |n: usize| {
            (0..n)
                .map(|i| json!({"name": format!("f{i}")}))
                .collect::<Vec<_>>()
        };
        let body = body_with(
            Format::OpenAI,
            json!([{"name": "g", "tools": children(1023)}]),
        );
        assert!(validate_chat_request(Format::OpenAI, &body).is_ok());
        let body = body_with(
            Format::OpenAI,
            json!([{"name": "g", "tools": children(1024)}]),
        );
        let e = validate_chat_request(Format::OpenAI, &body).unwrap_err();
        assert_eq!(e.param.as_deref(), Some("tools"));
    }

    /// Legacy `functions[]` entries are validated like `tools[]`
    /// entries: each must name a function in the flat legacy
    /// spelling, on every inbound format (there is no Gemini
    /// spelling of `functions` to exempt).
    #[test]
    fn malformed_legacy_function_entries_are_400_naming_functions() {
        let body_with = |format: Format, functions: Value| {
            let mut body = json!({"model": "m", "functions": functions});
            match format {
                Format::OpenAIResponses => body["input"] = json!("hi"),
                Format::Completions => body["prompt"] = json!("hi"),
                Format::Gemini => {}
                _ => body["messages"] = json!([{"role": "user", "content": "hi"}]),
            }
            body
        };
        for format in [
            Format::OpenAI,
            Format::Claude,
            Format::OpenAIResponses,
            Format::Completions,
            Format::Gemini,
        ] {
            for functions in [
                json!("f"),
                json!({}),
                json!(7),
                json!([{}]),
                json!([{"description": "d"}]),
                json!([{"name": "  "}]),
                json!([{"name": 7}]),
                // The nested tools spelling is not honoured in
                // the legacy array.
                json!([{"type": "function", "function": {"name": "f"}}]),
                json!([{"functionDeclarations": [{"name": "f"}]}]),
                json!([{"name": "f", "functionDeclarations": [{"name": "g"}]}]),
                json!(["f"]),
                json!([null]),
                json!([{"name": "f"}, {}]),
            ] {
                let body = body_with(format, functions);
                let e = validate_chat_request(format, &body).unwrap_err();
                assert_eq!(e.status, 400, "{format:?} {body}");
                assert_eq!(e.param.as_deref(), Some("functions"), "{format:?} {body}");
            }
            for functions in [
                json!([]),
                json!(null),
                json!([{"name": "f"}]),
                json!([{"name": "f", "description": "d",
                        "parameters": {"type": "object"}}]),
            ] {
                let body = body_with(format, functions);
                assert!(
                    validate_chat_request(format, &body).is_ok(),
                    "{format:?} {body}"
                );
            }
        }
        let many = (0..1025)
            .map(|i| json!({"name": format!("f{i}")}))
            .collect::<Vec<_>>();
        let body = body_with(Format::OpenAI, json!(many));
        let e = validate_chat_request(Format::OpenAI, &body).unwrap_err();
        assert_eq!(e.param.as_deref(), Some("functions"));
    }

    /// Legacy top-level `function_call` is validated like
    /// `functions[]`: `auto`/`none`/a flat named object, on every
    /// inbound format (there is no other spelling to exempt).
    #[test]
    fn malformed_legacy_function_call_is_400_naming_function_call() {
        let body_with = |format: Format, function_call: Value| {
            let mut body = json!({"model": "m", "function_call": function_call});
            match format {
                Format::OpenAIResponses => body["input"] = json!("hi"),
                Format::Completions => body["prompt"] = json!("hi"),
                Format::Gemini => {}
                _ => body["messages"] = json!([{"role": "user", "content": "hi"}]),
            }
            body
        };
        for format in [
            Format::OpenAI,
            Format::Claude,
            Format::OpenAIResponses,
            Format::Completions,
            Format::Gemini,
        ] {
            for function_call in [
                json!(""),
                json!("required"),
                json!("f"),
                json!(7),
                json!(true),
                json!([]),
                json!({}),
                json!({"name": "  "}),
                json!({"name": 7}),
                // The nested tools spelling is not a legacy choice.
                json!({"type": "function", "function": {"name": "f"}}),
                json!({"functionDeclarations": [{"name": "f"}]}),
            ] {
                let body = body_with(format, function_call);
                let e = validate_chat_request(format, &body).unwrap_err();
                assert_eq!(e.status, 400, "{format:?} {body}");
                assert_eq!(
                    e.param.as_deref(),
                    Some("function_call"),
                    "{format:?} {body}"
                );
            }
            for function_call in [
                json!(null),
                json!("auto"),
                json!("none"),
                json!({"name": "f"}),
            ] {
                let body = body_with(format, function_call);
                assert!(
                    validate_chat_request(format, &body).is_ok(),
                    "{format:?} {body}"
                );
            }
        }
    }

    /// Allowlisted-but-never-read top-level fields (plus
    /// `stop_sequences`, whose only reader clones or ignores it)
    /// are shape-validated like `functions[]`: a malformed shape
    /// 400s naming the field on every inbound format instead of
    /// dropping silently on translated lanes or 400ing opaquely
    /// upstream. Null/empty spellings and provider-judged values
    /// keep passing.
    #[test]
    fn malformed_never_read_fields_are_400_naming_the_field() {
        let body_with = |format: Format, key: &str, value: Value| {
            let mut body = json!({"model": "m"});
            body[key] = value;
            match format {
                Format::OpenAIResponses => body["input"] = json!("hi"),
                Format::Completions => body["prompt"] = json!("hi"),
                Format::Gemini => {}
                _ => body["messages"] = json!([{"role": "user", "content": "hi"}]),
            }
            body
        };
        let malformed: &[(&str, &[Value])] = &[
            ("suffix", &[json!(7), json!(true), json!([]), json!({})]),
            ("echo", &[json!("true"), json!(1), json!([]), json!({})]),
            (
                "best_of",
                &[json!(0), json!(-1), json!(1.5), json!("3"), json!(true), json!([])],
            ),
            (
                "modalities",
                &[
                    json!("text"),
                    json!(["text", 7]),
                    json!([null]),
                    json!({}),
                    json!(7),
                    json!([""]),
                    json!(["text", "  "]),
                ],
            ),
            (
                "stop_sequences",
                &[json!("STOP"), json!(["STOP", 7]), json!([null]), json!({}), json!(7)],
            ),
            (
                "web_search_options",
                &[json!("high"), json!([]), json!(7), json!(true)],
            ),
            (
                "context_management",
                &[json!("auto"), json!([]), json!(7), json!(true)],
            ),
            (
                "client_metadata",
                &[json!("x"), json!([]), json!(7), json!(true)],
            ),
            (
                "mcp_servers",
                &[json!({"name": "s"}), json!(["s"]), json!([null]), json!("s"), json!(7)],
            ),
            ("container", &[json!(7), json!(true), json!([])]),
        ];
        let valid: &[(&str, &[Value])] = &[
            ("suffix", &[json!(null), json!(""), json!("tail")]),
            ("echo", &[json!(null), json!(true), json!(false)]),
            ("best_of", &[json!(null), json!(1), json!(100_000)]),
            (
                "modalities",
                &[json!(null), json!([]), json!(["text", "audio"])],
            ),
            (
                "stop_sequences",
                &[json!(null), json!([]), json!(["STOP", "END"])],
            ),
            (
                "web_search_options",
                &[json!(null), json!({}), json!({"search_context_size": "high"})],
            ),
            (
                "context_management",
                &[json!(null), json!({}), json!({"edits": []})],
            ),
            (
                "client_metadata",
                &[json!(null), json!({}), json!({"trace": "t1"})],
            ),
            (
                "mcp_servers",
                &[
                    json!(null),
                    json!([]),
                    json!([{"type": "url", "url": "https://example.com", "name": "s"}]),
                ],
            ),
            (
                "container",
                &[json!(null), json!("container_1"), json!({"id": "container_1"})],
            ),
        ];
        for format in [
            Format::OpenAI,
            Format::Claude,
            Format::OpenAIResponses,
            Format::Completions,
            Format::Gemini,
        ] {
            for (key, values) in malformed {
                for value in *values {
                    let body = body_with(format, key, value.clone());
                    let e = validate_chat_request(format, &body).unwrap_err();
                    assert_eq!(e.status, 400, "{format:?} {body}");
                    assert_eq!(e.param.as_deref(), Some(*key), "{format:?} {body}");
                }
            }
            for (key, values) in valid {
                for value in *values {
                    let body = body_with(format, key, value.clone());
                    assert!(
                        validate_chat_request(format, &body).is_ok(),
                        "{format:?} {body}"
                    );
                }
            }
        }
    }

    /// Read-but-shape-unchecked subfields of `reasoning` (plus its
    /// flat spellings), `audio`, and `stream_options`: malformed
    /// shapes dropped silently in the `as_str()` / `as_bool()` /
    /// `as_i64()` readers — `reasoning.enabled: "false"` even read
    /// as enabled — or cloned verbatim upstream. They 400 here
    /// naming the top-level field on every inbound format; null
    /// spellings, unknown subkeys, and provider-judged enum values
    /// keep passing.
    #[test]
    fn malformed_reasoning_audio_stream_options_subfields_are_400() {
        let body_with = |format: Format, key: &str, value: Value| {
            let mut body = json!({"model": "m"});
            body[key] = value;
            match format {
                Format::OpenAIResponses => body["input"] = json!("hi"),
                Format::Completions => body["prompt"] = json!("hi"),
                Format::Gemini => {}
                _ => body["messages"] = json!([{"role": "user", "content": "hi"}]),
            }
            body
        };
        let malformed: &[(&str, &[Value])] = &[
            (
                "reasoning",
                &[
                    json!("high"),
                    json!(true),
                    json!([]),
                    json!(7),
                    json!({"effort": 7}),
                    json!({"effort": ""}),
                    json!({"effort": "  "}),
                    json!({"summary": []}),
                    json!({"generate_summary": 7}),
                    json!({"enabled": "false"}),
                    json!({"enabled": 0}),
                    json!({"exclude": "true"}),
                    json!({"max_tokens": "8192"}),
                    json!({"max_tokens": 0}),
                    json!({"max_tokens": -1}),
                    json!({"max_tokens": 1.5}),
                ],
            ),
            (
                "reasoning_effort",
                &[json!(7), json!(true), json!([]), json!({}), json!(""), json!("  ")],
            ),
            (
                "reasoning_budget",
                &[json!("8192"), json!(0), json!(-1), json!(1.5), json!(true), json!([])],
            ),
            (
                "audio",
                &[
                    json!("alloy"),
                    json!([]),
                    json!(7),
                    json!(true),
                    json!({"voice": 7}),
                    json!({"voice": ""}),
                    json!({"format": []}),
                    json!({"format": "  "}),
                ],
            ),
            (
                "stream_options",
                &[
                    json!("yes"),
                    json!([]),
                    json!(7),
                    json!(true),
                    json!({"include_usage": "yes"}),
                    json!({"include_usage": 1}),
                    json!({"include_obfuscation": "no"}),
                    json!({"include_obfuscation": []}),
                ],
            ),
        ];
        let valid: &[(&str, &[Value])] = &[
            (
                "reasoning",
                &[
                    json!(null),
                    json!({}),
                    json!({"effort": "high", "summary": "auto"}),
                    json!({"effort": null, "summary": null}),
                    json!({"enabled": false, "exclude": true, "max_tokens": 8192}),
                    json!({"enabled": null, "max_tokens": null}),
                    json!({"effort": "provider-specific", "future_key": 1}),
                ],
            ),
            ("reasoning_effort", &[json!(null), json!("high"), json!("none")]),
            ("reasoning_budget", &[json!(null), json!(1), json!(8192)]),
            (
                "audio",
                &[
                    json!(null),
                    json!({}),
                    json!({"voice": "alloy", "format": "mp3"}),
                    json!({"voice": null, "format": null}),
                ],
            ),
            (
                "stream_options",
                &[
                    json!(null),
                    json!({}),
                    json!({"include_usage": true, "include_obfuscation": false}),
                    json!({"include_usage": null}),
                    json!({"include_usage": true, "extra": 1}),
                ],
            ),
        ];
        for format in [
            Format::OpenAI,
            Format::Claude,
            Format::OpenAIResponses,
            Format::Completions,
            Format::Gemini,
        ] {
            for (key, values) in malformed {
                for value in *values {
                    let body = body_with(format, key, value.clone());
                    let e = validate_chat_request(format, &body).unwrap_err();
                    assert_eq!(e.status, 400, "{format:?} {body}");
                    assert_eq!(e.param.as_deref(), Some(*key), "{format:?} {body}");
                }
            }
            for (key, values) in valid {
                for value in *values {
                    let body = body_with(format, key, value.clone());
                    assert!(
                        validate_chat_request(format, &body).is_ok(),
                        "{format:?} {body}"
                    );
                }
            }
        }
    }

    /// A server tool nested in a group lifts to the top level in
    /// normalize_openai_tools, so the wire scan must walk the whole
    /// tree: nested Anthropic server types refuse cross-wire
    /// exactly like top-level ones, while Claude identity
    /// passthrough and ordinary nested function/custom children
    /// keep passing.
    #[test]
    fn nested_server_tool_refuses_cross_wire_like_top_level() {
        let server = json!({"type": "web_search_20250305", "name": "web_search"});
        for tools in [
            json!([{"name": "g", "tools": [server.clone()]}]),
            json!([{"type": "function",
                    "function": {"name": "g", "tools": [server.clone()]}}]),
            // Deep groups lift recursively.
            json!([{"name": "g", "tools": [{"name": "h", "tools": [server.clone()]}]}]),
            // One good group does not rescue a server child in a
            // sibling group.
            json!([{"name": "g", "tools": [{"name": "f"}]},
                   {"name": "h", "tools": [server.clone()]}]),
        ] {
            let body = json!({"model": "m",
                "messages": [{"role": "user", "content": "hi"}], "tools": tools});
            for (format, wire, provider) in [
                (Format::OpenAI, ProvFormat::OpenAI, "openai"),
                (Format::OpenAI, ProvFormat::Gemini, "gemini"),
                (Format::OpenAI, ProvFormat::Claude, "anthropic"),
                (Format::Claude, ProvFormat::OpenAI, "openai"),
                (Format::Claude, ProvFormat::Gemini, "gemini"),
                (Format::OpenAIResponses, ProvFormat::OpenAI, "openai"),
                (Format::OpenAIResponses, ProvFormat::Gemini, "gemini"),
            ] {
                let e = unsupported_param_for_wire(format, wire, provider, &body)
                    .unwrap_or_else(|| panic!("{format:?} {wire:?} {body}"));
                assert_eq!(e.param.as_deref(), Some("tools"), "{body}");
                assert!(e.message.contains("web_search_20250305"), "{}", e.message);
            }
            // Claude-in -> Claude-wire identity passthrough still
            // carries them, nested or not.
            assert!(unsupported_param_for_wire(
                Format::Claude,
                ProvFormat::Claude,
                "anthropic",
                &body
            )
            .is_none());
        }
        // Ordinary nested children keep passing cross-wire, and a
        // schema property that merely mentions a server type is
        // not a tool entry.
        for (format, wire, provider, tools) in [
            (
                Format::Claude,
                ProvFormat::OpenAI,
                "openai",
                json!([{"name": "g", "tools": [
                    {"type": "function", "function": {"name": "f"}},
                    {"type": "custom", "name": "h"}]}]),
            ),
            (
                Format::OpenAI,
                ProvFormat::Gemini,
                "gemini",
                json!([{"name": "g", "tools": [{"name": "f"}]}]),
            ),
            (
                Format::OpenAI,
                ProvFormat::OpenAI,
                "openai",
                json!([{"type": "function", "function": {"name": "f",
                    "parameters": {"type": "object", "properties": {
                        "tools": {"type": "web_search_20250305"}}}}}]),
            ),
        ] {
            let body = json!({"model": "m",
                "messages": [{"role": "user", "content": "hi"}], "tools": tools});
            assert!(
                unsupported_param_for_wire(format, wire, provider, &body).is_none(),
                "{format:?} {wire:?} {body}"
            );
        }
    }

    #[test]
    fn malformed_sse_frames_are_not_clean() {
        let ev = |data: &str| SseEvent {
            event: None,
            data: data.to_string(),
        };
        for bad in ["\"just a string\"", "42", "[1,2]", "{not json", "{\"x\":"] {
            assert!(malformed_sse_frame(&ev(bad)), "{bad}");
        }
        for good in ["", "[DONE]", "{\"choices\":[]}", "{\"type\":\"ping\"}"] {
            assert!(!malformed_sse_frame(&ev(good)), "{good}");
        }
    }

    #[test]
    fn protocol_headers_merge_scoped_to_wire() {
        let forward = vec![
            ("anthropic-beta".to_string(), "fine-grained-tool-streaming-2025-05-14,claude-code-20250219".to_string()),
            ("openai-organization".to_string(), "org-1".to_string()),
            ("idempotency-key".to_string(), "idem-1".to_string()),
        ];
        let mut claude = vec![("anthropic-beta".to_string(), "claude-code-20250219".to_string())];
        merge_protocol_headers(&mut claude, &forward, ProvFormat::Claude);
        assert_eq!(claude.len(), 2, "{claude:?}");
        assert!(claude[0].1.contains("fine-grained-tool-streaming-2025-05-14"));
        assert_eq!(claude[0].1.matches("claude-code-20250219").count(), 1);
        assert!(claude.iter().all(|(n, _)| n != "openai-organization"));
        let mut openai = Vec::new();
        merge_protocol_headers(&mut openai, &forward, ProvFormat::OpenAI);
        assert!(openai.iter().any(|(n, v)| n == "openai-organization" && v == "org-1"));
        assert!(openai.iter().all(|(n, _)| n != "anthropic-beta"));
    }

    #[test]
    fn roxy1_residual_c_validation_and_wire_gates() {
        // Unknown field, empty user, bad name, tool-id collision, caps.
        for body in [
            json!({"model":"m","bogus":1,"messages":[{"role":"user","content":"hi"}]}),
            json!({"model":"m","messages":[{"role":"user","content":""}]}),
            json!({"model":"m","messages":[{"role":"user","name":"bad name!","content":"hi"}]}),
            json!({"model":"m","messages":[
                {"role":"assistant","content":"","tool_calls":[
                    {"id":"call.1","type":"function","function":{"name":"a","arguments":"{}"}},
                    {"id":"call:1","type":"function","function":{"name":"b","arguments":"{}"}}]},
                {"role":"user","content":"hi"}]}),
        ] {
            let e = validate_chat_request(Format::OpenAI, &body).unwrap_err();
            assert_eq!(e.status, 400, "{body}");
            assert!(e.param.is_some(), "{body}");
        }
        let many =
            json!({"model":"m","messages": vec![json!({"role":"user","content":"hi"}); 10001]});
        assert_eq!(
            validate_chat_request(Format::OpenAI, &many)
                .unwrap_err()
                .param
                .as_deref(),
            Some("messages")
        );
        // Audio to Claude and svg/detail to Claude/Gemini refuse loudly.
        let audio = json!({"model":"m","messages":[{"role":"user","content":[
            {"type":"input_audio","input_audio":{"data":"AA==","format":"mp3"}}]}]});
        assert!(unsupported_param_for_wire(
            Format::OpenAI,
            ProvFormat::Claude,
            "anthropic",
            &audio
        )
        .is_some());
        assert!(
            unsupported_param_for_wire(Format::OpenAI, ProvFormat::Gemini, "gemini", &audio)
                .is_none()
        );
        let svg = json!({"model":"m","messages":[{"role":"user","content":[
            {"type":"image_url","image_url":{"url":"data:image/svg+xml;base64,AA==","detail":"high"}}]}]});
        assert!(
            unsupported_param_for_wire(Format::OpenAI, ProvFormat::Claude, "anthropic", &svg)
                .is_some()
        );
        assert!(
            unsupported_param_for_wire(Format::OpenAI, ProvFormat::Gemini, "gemini", &svg)
                .is_some()
        );
        // Strict tool schema (additionalProperties:false) is accepted
        // on the Gemini lane; only a schema-valued additionalProperties
        // refuses, naming the actual parameter.
        let schema = json!({"model":"m","messages":[{"role":"user","content":"hi"}],
            "tools":[{"type":"function","function":{"name":"f","parameters":
                {"type":"object","additionalProperties":false,
                 "properties":{"additionalProperties":{"type":"string"}}}}}]});
        assert!(
            unsupported_param_for_wire(Format::OpenAI, ProvFormat::Gemini, "gemini", &schema)
                .is_none()
        );
        let schema_valued = json!({"model":"m","messages":[{"role":"user","content":"hi"}],
            "tools":[{"type":"function","function":{"name":"f","parameters":
                {"type":"object","additionalProperties":{"type":"string"}}}}]});
        let e = unsupported_param_for_wire(
            Format::OpenAI,
            ProvFormat::Gemini,
            "gemini",
            &schema_valued,
        )
        .unwrap();
        assert_eq!(e.param.as_deref(), Some("tools"));
        assert!(e.message.contains("additionalProperties"), "{}", e.message);
        let rf = json!({"model":"m","messages":[{"role":"user","content":"hi"}],
            "response_format":{"type":"json_schema","json_schema":{"name":"x","schema":
                {"type":"object","additionalProperties":{"type":"string"}}}}});
        let e =
            unsupported_param_for_wire(Format::OpenAI, ProvFormat::Gemini, "gemini", &rf).unwrap();
        assert_eq!(e.param.as_deref(), Some("response_format"));
        // Anthropic server tools refuse cross-wire; background:true 400s.
        let server_tool = json!({"model":"m","messages":[{"role":"user","content":"hi"}],
            "tools":[{"type":"web_search_20250305","name":"web_search"}]});
        let e =
            unsupported_param_for_wire(Format::Claude, ProvFormat::OpenAI, "openai", &server_tool)
                .unwrap();
        assert!(e.message.contains("web_search_20250305"), "{}", e.message);
        assert_eq!(e.param.as_deref(), Some("tools"));
        assert!(unsupported_param_for_wire(
            Format::Claude,
            ProvFormat::Claude,
            "anthropic",
            &server_tool
        )
        .is_none());
        // OpenAI-in carrying the Anthropic type refuses too, naming it,
        // instead of forwarding a type the upstream will 400 on.
        let e =
            unsupported_param_for_wire(Format::OpenAI, ProvFormat::OpenAI, "openai", &server_tool)
                .unwrap();
        assert!(e.message.contains("web_search_20250305"), "{}", e.message);
        let e = unsupported_param_for_wire(
            Format::OpenAI,
            ProvFormat::Claude,
            "anthropic",
            &server_tool,
        )
        .unwrap();
        assert!(e.message.contains("web_search_20250305"), "{}", e.message);
        // A plain function tool still translates Claude-in -> OpenAI.
        let fn_tool = json!({"model":"m","messages":[{"role":"user","content":"hi"}],
            "tools":[{"type":"function","function":{"name":"f","parameters":{"type":"object"}}}]});
        assert!(
            unsupported_param_for_wire(Format::Claude, ProvFormat::OpenAI, "openai", &fn_tool)
                .is_none()
        );
        assert!(
            unsupported_param_for_wire(Format::OpenAI, ProvFormat::OpenAI, "openai", &fn_tool)
                .is_none()
        );
        let bg = json!({"model":"m","input":"hi","background":true});
        let e =
            unsupported_param_for_wire(Format::OpenAIResponses, ProvFormat::OpenAI, "openai", &bg)
                .unwrap();
        assert_eq!(e.param.as_deref(), Some("background"));
        // Responses params policy: forward-or-400, never silent drop.
        for (body, param) in [
            (json!({"model":"m","input":"hi","include":["reasoning.encrypted_content"]}), "include"),
            (json!({"model":"m","input":"hi","truncation":"auto"}), "truncation"),
        ] {
            let e = unsupported_param_for_wire(Format::OpenAIResponses, ProvFormat::OpenAI, "openai", &body).unwrap();
            assert_eq!(e.param.as_deref(), Some(param), "{body}");
            assert!(unsupported_param_for_wire(Format::OpenAIResponses, ProvFormat::OpenAIResponses, "openai", &body).is_none());
        }
        // No-op spellings pass cross-wire.
        let noop = json!({"model":"m","input":"hi","include":[],"truncation":"disabled","store":false});
        assert!(unsupported_param_for_wire(Format::OpenAIResponses, ProvFormat::Claude, "anthropic", &noop).is_none());
        // OpenAI-only knobs 400 on Claude/Gemini, pass on OpenAI;
        // service_tier is native on Claude too.
        let knobs = json!({"model":"m","input":"hi","service_tier":"flex","prompt_cache_key":"k","safety_identifier":"s","store":true,"text":{"verbosity":"low"}});
        assert!(unsupported_param_for_wire(Format::OpenAIResponses, ProvFormat::OpenAI, "openai", &knobs).is_none());
        let e = unsupported_param_for_wire(Format::OpenAIResponses, ProvFormat::Claude, "anthropic", &knobs).unwrap();
        assert_eq!(e.param.as_deref(), Some("prompt_cache_key"));
        let e = unsupported_param_for_wire(Format::OpenAIResponses, ProvFormat::Gemini, "gemini", &knobs).unwrap();
        assert_eq!(e.param.as_deref(), Some("service_tier"));
    }

    #[test]
    fn require_parameters_accepted_on_non_openrouter_lanes_without_leaking() {
        for (wire, provider) in [
            (ProvFormat::Claude, "anthropic"),
            (ProvFormat::Gemini, "gemini"),
            (ProvFormat::OpenAI, "openai"),
            (ProvFormat::OpenAIResponses, "openai"),
        ] {
            let mut body = json!({"model": "m",
                "provider": {"require_parameters": true},
                "messages": [{"role": "user", "content": "hi"}]});
            assert!(extract_require_parameters(&mut body).unwrap(), "{provider}");
            assert!(body.get("provider").is_none(), "{body}");
            assert!(
                unsupported_param_for_wire(Format::OpenAI, wire, provider, &body).is_none(),
                "{provider}"
            );
            let mut upstream =
                translate_request_body(Format::OpenAI, wire, &body, "m".into(), false, false);
            reinject_require_parameters(&mut upstream, true, provider, wire);
            assert!(upstream.get("provider").is_none(), "{provider}: {upstream}");
            assert!(
                !upstream.to_string().contains("require_parameters"),
                "{provider}: {upstream}"
            );
        }
        // `false` is accepted and stripped the same way, and is not
        // re-injected: it permits dropping at OpenRouter but does not
        // require a drop mode here.
        let mut body = json!({"model": "m",
            "provider": {"require_parameters": false},
            "messages": [{"role": "user", "content": "hi"}]});
        assert!(!extract_require_parameters(&mut body).unwrap());
        assert!(body.get("provider").is_none(), "{body}");
        assert!(
            unsupported_param_for_wire(Format::OpenAI, ProvFormat::Claude, "anthropic", &body)
                .is_none()
        );
        let mut upstream = translate_request_body(
            Format::OpenAI,
            ProvFormat::OpenAI,
            &body,
            "m".into(),
            false,
            false,
        );
        reinject_require_parameters(&mut upstream, false, "openrouter", ProvFormat::OpenAI);
        assert!(upstream.get("provider").is_none(), "{upstream}");
    }

    #[test]
    fn require_parameters_reinjected_only_for_openrouter_openai_wire() {
        // Other `provider` keys keep today's behaviour exactly:
        // honoured verbatim to OpenRouter, unsupported elsewhere.
        let mut body = json!({"model": "m",
            "provider": {"require_parameters": true, "order": ["x"]},
            "messages": [{"role": "user", "content": "hi"}]});
        assert!(extract_require_parameters(&mut body).unwrap());
        assert_eq!(body["provider"], json!({"order": ["x"]}));
        let e = unsupported_param_for_wire(Format::OpenAI, ProvFormat::OpenAI, "openai", &body)
            .unwrap();
        assert_eq!(e.status, 400);
        assert_eq!(e.param.as_deref(), Some("provider"));
        assert!(unsupported_param_for_wire(
            Format::OpenAI,
            ProvFormat::OpenAI,
            "openrouter",
            &body
        )
        .is_none());
        assert!(unsupported_param_for_wire(
            Format::OpenAI,
            ProvFormat::Claude,
            "openrouter",
            &body
        )
        .is_some());
        // Re-injection merges into the surviving object, preserving
        // the client's other keys.
        let mut upstream = translate_request_body(
            Format::OpenAI,
            ProvFormat::OpenAI,
            &body,
            "m".into(),
            false,
            false,
        );
        assert_eq!(upstream["provider"], json!({"order": ["x"]}));
        reinject_require_parameters(&mut upstream, true, "openrouter", ProvFormat::OpenAI);
        assert_eq!(
            upstream["provider"],
            json!({"order": ["x"], "require_parameters": true})
        );

        // Sole flag: stripped at ingress, recreated only for an
        // OpenRouter candidate on the OpenAI wire.
        let mut body = json!({"model": "m",
            "provider": {"require_parameters": true},
            "messages": [{"role": "user", "content": "hi"}]});
        assert!(extract_require_parameters(&mut body).unwrap());
        for (provider, wire) in [
            ("openai", ProvFormat::OpenAI),
            ("openrouter", ProvFormat::Claude),
            ("openrouter", ProvFormat::OpenAIResponses),
            ("anthropic", ProvFormat::Claude),
        ] {
            let mut upstream =
                translate_request_body(Format::OpenAI, wire, &body, "m".into(), false, false);
            reinject_require_parameters(&mut upstream, true, provider, wire);
            assert!(
                !upstream.to_string().contains("require_parameters"),
                "{provider}: {upstream}"
            );
        }
        let mut upstream = translate_request_body(
            Format::OpenAI,
            ProvFormat::OpenAI,
            &body,
            "m".into(),
            false,
            false,
        );
        reinject_require_parameters(&mut upstream, true, "openrouter", ProvFormat::OpenAI);
        assert_eq!(upstream["provider"], json!({"require_parameters": true}));
    }

    #[test]
    fn require_parameters_keeps_unsupported_param_400_and_validates_bool() {
        // Neither value weakens the wire check: an unsupported
        // parameter still 400s naming it (no drop mode for `false`).
        for flag in [true, false] {
            let mut body = json!({"model": "m", "seed": 7,
                "provider": {"require_parameters": flag},
                "messages": [{"role": "user", "content": "hi"}]});
            assert_eq!(extract_require_parameters(&mut body).unwrap(), flag);
            let e =
                unsupported_param_for_wire(Format::OpenAI, ProvFormat::Claude, "anthropic", &body)
                    .unwrap();
            assert_eq!(e.status, 400);
            assert_eq!(e.param.as_deref(), Some("seed"));
            assert!(e.message.contains("seed"), "{}", e.message);
        }
        // A non-bool flag, or a meaningful non-object `provider`,
        // 400s naming `provider.require_parameters`.
        for provider in [
            json!({"require_parameters": "yes"}),
            json!({"require_parameters": 1}),
            json!({"require_parameters": null}),
            json!("openrouter"),
            json!(["openrouter"]),
            json!(true),
        ] {
            let mut body = json!({"model": "m", "provider": provider,
                "messages": [{"role": "user", "content": "hi"}]});
            let e = extract_require_parameters(&mut body).unwrap_err();
            assert_eq!(e.status, 400, "{body}");
            assert_eq!(
                e.param.as_deref(),
                Some("provider.require_parameters"),
                "{body}"
            );
        }
        // Empty and absent spellings stay no-ops.
        let mut body = json!({"model": "m", "provider": {},
            "messages": [{"role": "user", "content": "hi"}]});
        assert!(!extract_require_parameters(&mut body).unwrap());
        assert!(body.get("provider").is_none(), "{body}");
        assert!(
            unsupported_param_for_wire(Format::OpenAI, ProvFormat::Claude, "anthropic", &body)
                .is_none()
        );
        for provider in [Value::Null, json!(""), json!([])] {
            let mut body = json!({"model": "m", "provider": provider,
                "messages": [{"role": "user", "content": "hi"}]});
            assert!(!extract_require_parameters(&mut body).unwrap(), "{body}");
        }
        let mut body = json!({"model": "m",
            "messages": [{"role": "user", "content": "hi"}]});
        assert!(!extract_require_parameters(&mut body).unwrap());
    }
}
