//! Subscription-only provider request shaping and dispatch. Responses and
//! Gemini SSE are left streaming; the normal gateway pipeline translates
//! them for all clients. Every subscription request — chat, model/project
//! discovery and OAuth refresh — leaves through the same egress dispatch
//! as the other lanes (`exit_for_egress` -> `execute_via`), so account
//! pins, provider assignments, the global chain, relay rewrites,
//! fail-closed egress and the per-egress throttle all apply here too.
use crate::{errors::ApiError, oauth::OAuthCredentials, state::AppState};
use bytes::Bytes;
use serde_json::{json, Value};
use std::sync::Arc;
use super::executor::UpstreamResponse;

pub fn shape_codex(body: &mut Value, model: &str) {
    body["model"] = json!(model);
    body["stream"] = json!(true);
    body["store"] = json!(false);
    if body.get("instructions").and_then(Value::as_str).is_none_or(str::is_empty) {
        body["instructions"] = json!("You are a helpful coding assistant.");
    }
    if let Some(object) = body.as_object_mut() {
        for field in ["max_tokens", "max_output_tokens", "max_completion_tokens", "temperature", "top_p", "stream_options", "user", "metadata", "truncation", "background", "session_id", "conversation_id"] {
            object.remove(field);
        }
    }
}

/// Match the original gateway's system-only compatibility normalization.
/// Known harness markers can elicit RESOURCE_EXHAUSTED even with quota left;
/// never rewrite user messages or tool results.
fn normalize_antigravity_system(request: &mut Value) {
    let Some(parts) = request.pointer_mut("/systemInstruction/parts").and_then(Value::as_array_mut) else { return; };
    fn replace_ascii(text: &str, from: &str, to: &str) -> String {
        let lower = text.to_ascii_lowercase();
        let mut output = String::new();
        let mut offset = 0;
        while let Some(index) = lower[offset..].find(from) {
            let index = offset + index;
            output.push_str(&text[offset..index]);
            output.push_str(to);
            offset = index + from.len();
        }
        output.push_str(&text[offset..]);
        output
    }
    for part in parts {
        let Some(text) = part.get_mut("text") else { continue; };
        let Some(original) = text.as_str() else { continue; };
        let mut normalized = String::new();
        for line in original.split_inclusive('\n') {
            let lower = line.to_ascii_lowercase();
            let cut = ["you are a claude agent", "built on anthropic's claude agent sdk",
                "you are claude code", "you are an ai assistant created by anthropic"]
                .iter().filter_map(|marker| lower.find(marker).filter(|i| {
                    *i == 0 || !lower.as_bytes()[i - 1].is_ascii_alphanumeric()
                })).min();
            if let Some(cut) = cut {
                normalized.push_str(&line[..cut]);
                if line.ends_with('\n') { normalized.push('\n'); }
            } else { normalized.push_str(line); }
        }
        for (from, to) in [
            ("<system-conventions>", "<conventions>"), ("</system-conventions>", "</conventions>"),
            ("<system_conventions>", "<conventions>"), ("</system_conventions>", "</conventions>"),
            ("<system-directive>", "<instructions>"), ("</system-directive>", "</instructions>"),
            ("<system_directive>", "<instructions>"), ("</system_directive>", "</instructions>"),
            ("<critical>", "<important>"), ("</critical>", "</important>"),
            ("oh my pi coding harness", "AI coding assistant"), ("oh my pi", "coding assistant"),
            ("omp live", "coding assistant live"),
        ] { normalized = replace_ascii(&normalized, from, to); }
        *text = json!(normalized);
    }
}

pub fn shape_antigravity(body: &mut Value, model: &str, oauth: &OAuthCredentials, account_id: &str) -> Result<(), ApiError> {
    let project = oauth.project_id.as_deref().filter(|p| !p.trim().is_empty())
        .or_else(|| oauth.metadata_str("projectId"))
        .filter(|p| *p != "__REQUIRES_GCP_PROJECT__")
        .ok_or_else(|| ApiError::new(422, "Antigravity requires a Cloud Code project ID; configure projectId on this account"))?;
    let upstream_model = match model {
        "gemini-3.1-pro-high" => "gemini-pro-agent",
        "gemini-3.7-flash" | "gemini-3.7-flash-high" | "gemini-3.7-flash-medium" | "gemini-3.7-flash-low" => "gemini-3.7-flash-tiered",
        "gemini-3.8-flash" | "gemini-3.8-flash-tiered" => "gemini-3.8-flash-high",
        "gemini-claude-sonnet-4-5" | "gemini-claude-sonnet-4-5-thinking" => "claude-sonnet-4-6",
        "gemini-claude-opus-4-5-thinking" => "claude-opus-4-6-thinking",
        other => other,
    };
    let mut request = body.clone();
    if let Some(object) = request.as_object_mut() { object.remove("model"); object.remove("stream"); }
    normalize_antigravity_system(&mut request);
    // Native Cloud Code session IDs are signed FNV-1a account hashes.
    let mut hash = 0xcbf29ce484222325u64;
    for b in account_id.bytes() { hash = (hash ^ u64::from(b)).wrapping_mul(0x100000001b3); }
    request["sessionId"] = json!((hash as i64).to_string());
    if let Some(contents) = request.get_mut("contents").and_then(Value::as_array_mut) {
        for content in contents.iter_mut() {
            if let Some(parts) = content.get_mut("parts").and_then(Value::as_array_mut) {
                for part in parts {
                    // Tool calls replayed without native signatures require
                    // the same sentinel used by npm OmniRoute.
                    if part.get("functionCall").is_some() && part.get("thoughtSignature").is_none() {
                        part["thoughtSignature"] = json!("skip_thought_signature_validator");
                    }
                }
            }
        }
        // New Gemini and Claude endpoints reject a trailing assistant turn.
        if contents.len() > 1 && contents.last().and_then(|c| c.get("role")).and_then(Value::as_str) == Some("model") {
            contents.pop();
        }
    }
    // The VALIDATED overwrite below discards the caller's
    // functionCallingConfig, so an `allowed_tools` restriction
    // (allowedFunctionNames) or a NONE mode must be enforced on the
    // declarations themselves first — otherwise the excluded tools
    // become callable again on this lane. Every camelCase and
    // snake_case spelling at every level (toolConfig/tool_config,
    // functionCallingConfig/function_calling_config,
    // allowedFunctionNames/allowed_function_names) is read:
    // honouring only the first laundered a restriction in another
    // spelling into unrestricted VALIDATED, and the unread
    // spelling was forwarded for the upstream to honour instead.
    // When spellings disagree on mode or name list — present vs
    // absent counts — there is no safe reading, so fail closed as
    // NONE with no tools, like a restriction that is present but
    // malformed (not an array, empty, blank/non-string entries).
    // tool_config is removed after reading; only toolConfig is
    // forwarded.
    let mut fcc_variants: Vec<Value> = Vec::new();
    let mut malformed_config = false;
    for top_key in ["toolConfig", "tool_config"] {
        let Some(tool_config) = request.get(top_key).filter(|v| !v.is_null()) else {
            continue;
        };
        let Some(tool_config) = tool_config.as_object() else {
            malformed_config = true;
            continue;
        };
        for inner_key in ["functionCallingConfig", "function_calling_config"] {
            let Some(fcc) = tool_config.get(inner_key).filter(|v| !v.is_null()) else {
                continue;
            };
            if fcc.is_object() {
                fcc_variants.push(fcc.clone());
            } else {
                malformed_config = true;
            }
        }
    }
    if let Some(object) = request.as_object_mut() {
        object.remove("tool_config");
    }
    // One mode observation per variant, so a spelling that omits
    // the mode disagrees with one that forbids tools.
    let mode_obs: Vec<Option<Value>> = fcc_variants
        .iter()
        .map(|c| c.get("mode").filter(|v| !v.is_null()).cloned())
        .collect();
    let modes_agree = mode_obs.windows(2).all(|pair| match (&pair[0], &pair[1]) {
        (None, None) => true,
        (Some(a), Some(b)) => match (a.as_str(), b.as_str()) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => a == b,
        },
        _ => false,
    });
    let fcc_mode = mode_obs
        .first()
        .cloned()
        .flatten()
        .and_then(|mode| mode.as_str().map(str::to_string));
    // A present mode that is not a known mode string is a
    // restriction this lane cannot read (`mode: 123`,
    // `mode: ["NONE"]`, blank/padded/unknown spellings):
    // overwriting it with VALIDATED laundered it into
    // unrestricted tool use, so it is malformed like a
    // non-object config.
    if mode_obs.iter().flatten().any(|mode| {
        !mode.as_str().is_some_and(|mode| {
            ["MODE_UNSPECIFIED", "AUTO", "ANY", "NONE", "VALIDATED"]
                .iter()
                .any(|known| mode.eq_ignore_ascii_case(known))
        })
    }) {
        malformed_config = true;
    }
    // Every name-list spelling occurrence, plus an absent
    // observation for a variant carrying no list while other
    // spellings are present: restricted vs unrestricted is a
    // disagreement, not a merge.
    let mut allowed_obs: Vec<Option<Value>> = Vec::new();
    for c in &fcc_variants {
        let mut in_variant: Vec<Value> = Vec::new();
        for key in ["allowedFunctionNames", "allowed_function_names"] {
            if let Some(names) = c.get(key) {
                in_variant.push(names.clone());
            }
        }
        if in_variant.is_empty() {
            if fcc_variants.len() > 1 {
                allowed_obs.push(None);
            }
        } else {
            allowed_obs.extend(in_variant.into_iter().map(Some));
        }
    }
    let lists_agree = |a: &Value, b: &Value| -> bool {
        let as_set = |v: &Value| -> Option<Vec<String>> {
            let mut names: Vec<String> = v
                .as_array()?
                .iter()
                .map(|name| name.as_str().map(str::to_string))
                .collect::<Option<Vec<String>>>()?;
            names.sort();
            names.dedup();
            Some(names)
        };
        match (as_set(a), as_set(b)) {
            (Some(a), Some(b)) => a == b,
            _ => a == b,
        }
    };
    // Cap the name list before any scan of it: agreement sorting
    // and the declaration retain below must not be quadratic (or
    // even linearithmic) in an attacker-sized list. Past the cap
    // the restriction is malformed and fails closed.
    const MAX_ALLOWED_NAMES: usize = 1024;
    let oversized_names = allowed_obs.iter().flatten().any(|names| {
        names
            .as_array()
            .is_some_and(|names| names.len() > MAX_ALLOWED_NAMES)
    });
    let allowed_agree = !oversized_names
        && allowed_obs
            .windows(2)
            .all(|pair| match (&pair[0], &pair[1]) {
                (None, None) => true,
                (Some(a), Some(b)) => lists_agree(a, b),
                _ => false,
            });
    let restriction = allowed_obs.iter().find_map(|obs| obs.as_ref());
    let allowed_names: Option<Vec<String>> = restriction.map(|names| {
        names
            .as_array()
            .filter(|names| {
                !names.is_empty()
                    && names
                        .iter()
                        .all(|name| name.as_str().is_some_and(|name| !name.trim().is_empty()))
            })
            .map(|names| {
                names
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    });
    // Disagreeing spellings, any malformed config (a single
    // `{toolConfig: "NONE"}` included — requiring a second slot
    // laundered it into VALIDATED), or a present-but-unusable
    // restriction (empty name list) all fail closed.
    let fail_closed = !modes_agree
        || !allowed_agree
        || malformed_config
        || matches!(&allowed_names, Some(names) if names.is_empty());
    let allowed_names = allowed_names.unwrap_or_default();
    // One budget across every declaration plus responseSchema: this
    // is a second pass over already-expanded schemas, so a
    // per-declaration allowance would re-multiply the aggregate.
    let mut schema_budget = crate::translate::gemini::MAX_REQUEST_SCHEMA_UNITS;
    if fail_closed {
        if let Some(object) = request.as_object_mut() {
            object.remove("tools");
        }
        request["toolConfig"] = json!({"functionCallingConfig":{"mode":"NONE"}});
    } else {
        // Hashed once: a linear scan of the subset per declaration
        // is quadratic in (declarations x allowed names).
        let allowed_set: std::collections::HashSet<&str> =
            allowed_names.iter().map(String::as_str).collect();
        if let Some(tools) = request.get_mut("tools").and_then(Value::as_array_mut) {
            for tool in tools.iter_mut() {
                // Prune/sanitize BOTH declaration spellings: an
                // entry carrying both keys kept the unexamined
                // one's excluded declarations.
                for key in ["functionDeclarations", "function_declarations"] {
                    if let Some(declarations) = tool.get_mut(key).and_then(Value::as_array_mut) {
                        if !allowed_names.is_empty() {
                            declarations.retain(|declaration| {
                                declaration
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .is_some_and(|name| allowed_set.contains(name))
                            });
                        }
                        for declaration in declarations {
                            if let Some(parameters) = declaration.get_mut("parameters") {
                                *parameters =
                                    crate::translate::gemini::sanitize_tool_schema_with_budget(
                                        parameters,
                                        &mut schema_budget,
                                    );
                            }
                        }
                    }
                }
                if !allowed_names.is_empty() {
                    // Sibling built-in entries (googleSearch etc.)
                    // in the same tool object are not in the
                    // subset: only declaration groups survive.
                    if let Some(object) = tool.as_object_mut() {
                        object.retain(|key, _| {
                            matches!(
                                key.as_str(),
                                "functionDeclarations" | "function_declarations"
                            )
                        });
                    }
                }
            }
            if !allowed_names.is_empty() {
                tools.retain(|tool| {
                    ["functionDeclarations", "function_declarations"]
                        .iter()
                        .any(|key| {
                            tool.get(key)
                                .and_then(Value::as_array)
                                .is_some_and(|d| !d.is_empty())
                        })
                });
            }
        }
        let has_tools = request
            .get("tools")
            .and_then(Value::as_array)
            .is_some_and(|t| !t.is_empty());
        let mode_none = fcc_mode
            .as_deref()
            .is_some_and(|mode| mode.eq_ignore_ascii_case("NONE"));
        if mode_none {
            // Canonical NONE in the one forwarded spelling:
            // overwriting it with VALIDATED re-enabled a toolset
            // the client forbade, and a snake-only or lowercase
            // none kept verbatim left the forbiddance in a
            // spelling or case the upstream may not honour
            // while the declarations rode along.
            request["toolConfig"] = json!({"functionCallingConfig":{"mode":"NONE"}});
        } else if has_tools {
            request["toolConfig"] = json!({"functionCallingConfig":{"mode":"VALIDATED"}});
        } else if !allowed_names.is_empty() {
            // The subset named nothing offered: no declarations
            // survive, so nothing excluded is reachable; keep the
            // restriction, canonicalized to toolConfig, for the
            // upstream to judge instead of dropping it into
            // unrestricted chat. An emptied tools array is
            // removed rather than sent.
            if let Some(object) = request.as_object_mut() {
                object.remove("tools");
            }
            let mut fcc = serde_json::Map::new();
            if let Some(mode) = &fcc_mode {
                fcc.insert("mode".into(), json!(mode));
            }
            fcc.insert("allowedFunctionNames".into(), json!(allowed_names));
            request["toolConfig"] = json!({"functionCallingConfig": Value::Object(fcc)});
        } else if request
            .pointer("/toolConfig/functionCallingConfig")
            .filter(|v| !v.is_null())
            .is_some()
        {
            // Keep the caller's camel config, minus any snake
            // duplicates inside it: one spelling forwarded.
            if let Some(tool_config) = request.get_mut("toolConfig").and_then(Value::as_object_mut)
            {
                tool_config.remove("function_calling_config");
                if let Some(fcc) = tool_config
                    .get_mut("functionCallingConfig")
                    .and_then(Value::as_object_mut)
                {
                    fcc.remove("allowed_function_names");
                }
            }
        } else if let Some(mode) = &fcc_mode {
            // Snake-only config (or a camel shell carrying none)
            // with no tools: forward the mode in canonical
            // spelling instead of dropping it with tool_config.
            request["toolConfig"] = json!({"functionCallingConfig":{"mode": mode}});
        }
    }
    if let Some(schema) = request.pointer_mut("/generationConfig/responseSchema") {
        *schema = crate::translate::gemini::sanitize_tool_schema_with_budget(schema, &mut schema_budget);
    }
    *body = json!({
        "project": project, "model": upstream_model, "request": request,
        "requestId": format!("agent/{}/{}", std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis(),
            &uuid::Uuid::new_v4().simple().to_string()[..8]),
        "userAgent": "antigravity", "requestType": "agent"
    });
    Ok(())
}

/// The one subscription dispatch: resolve the exit (account pin > provider
/// assignment, composed with the global chain, then the pool roster),
/// queue on that exit's throttle bucket, and send through the cached
/// client for the exit. A configured egress that cannot be built fails
/// closed here; nothing dials direct around it, and no fresh
/// `reqwest::Client` is built per request.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch(
    state: &Arc<AppState>,
    provider: &str,
    connection_id: &str,
    pinned_proxy: Option<&str>,
    url: &str,
    method: reqwest::Method,
    headers: Vec<(String, String)>,
    body: Option<Bytes>,
    timeout_ms: u64,
    network_error: &str,
) -> Result<UpstreamResponse, ApiError> {
    // A caller passing the global ceiling (or the per-connection value
    // itself) gets the per-connection extras timeout, which may exceed
    // the global; an explicit smaller cap (discovery's 30s, probe
    // budgets) stays a cap.
    let global_ms = state.effective_timeouts().request_ms;
    let per_connection_ms = state.request_timeout_for(connection_id);
    let timeout_ms = if timeout_ms >= global_ms {
        per_connection_ms
    } else {
        timeout_ms.min(per_connection_ms)
    };
    let (exit, headers) =
        state.exit_for_egress(provider, connection_id, pinned_proxy, url, None, headers)?;
    if let Some(key) = exit.throttle_key().map(str::to_string) {
        let max_wait = std::time::Duration::from_millis(state.config.rate_max_wait_ms);
        if !state.wait_egress_slot(&key, max_wait).await {
            let mut error = ApiError::new(
                429,
                "egress throttle wait exceeded; retry later",
            );
            error.code = "egress_throttle".to_string();
            return Err(error);
        }
    }
    state
        .upstream
        .execute_via(exit, url, method, headers, body, timeout_ms)
        .await
        .map_err(|error| {
            // BLOCK9: connect/DNS/proxy-setup failure — the
            // upstream never saw the request. Carry the code
            // so subscription and search lanes fold it as
            // local and never overwrite a proven quota A.
            let mut api = ApiError::new(502, network_error.to_string());
            if error.is_connect_phase() {
                api.code = crate::upstream::executor::CONNECT_PHASE_CODE.to_string();
            }
            api
        })
}

fn bearer_headers(token: &str) -> Vec<(String, String)> {
    // Never `Bearer ` with an empty token: a missing OAuth token is a
    // caller error surfaced before dispatch, not a header.
    if token.trim().is_empty() {
        return Vec::new();
    }
    vec![("authorization".into(), format!("Bearer {}", token.trim()))]
}

/// A subscription dispatch failure, split by whether the
/// upstream produced a verdict. `local` failures (OAuth
/// refresh, account/token/project setup, egress resolution or
/// throttle, connect/egress transport, attempt budget,
/// refresh-after-401) never reached the inference upstream
/// and must not overwrite a dispatched sibling verdict;
/// dispatched failures (network, read) stand.
pub struct SubscriptionFailure {
    pub error: ApiError,
    pub local: bool,
}

impl SubscriptionFailure {
    fn local(error: ApiError) -> Self {
        Self { error, local: true }
    }
    fn dispatched(error: ApiError) -> Self {
        Self { error, local: false }
    }
}

pub async fn execute(
    state: &Arc<AppState>, provider: &str, connection_id: &str, model: &str,
    base_url: &str, body: Value,
) -> Result<UpstreamResponse, ApiError> {
    execute_with_budget(
        state, provider, connection_id, model, base_url, body,
        &crate::router::combo::AttemptBudget::new(),
    ).await.map_err(|failure| failure.error)
}

/// [`execute`] drawing each dispatch — including the refresh retry after a
/// 401 — from the caller's per-request attempt budget, so a sibling fan-out
/// cannot double its upstream calls through token refreshes.
#[allow(clippy::result_large_err)]
pub async fn execute_with_budget(
    state: &Arc<AppState>, provider: &str, connection_id: &str, model: &str,
    base_url: &str, body: Value, budget: &crate::router::combo::AttemptBudget,
) -> Result<UpstreamResponse, SubscriptionFailure> {
    let mut oauth = state.oauth.credentials(state, connection_id, None).await
        .map_err(SubscriptionFailure::local)?;
    for attempt in 0..2 {
        let conn = state.provider_connections.get(connection_id)
            .ok_or_else(|| SubscriptionFailure::local(
                ApiError::new(401, "OAuth account removed")))?;
        let mut request = body.clone();
        let base = base_url.trim_end_matches('/');
        if provider == "antigravity" && oauth.project_id.as_deref().filter(|p| !p.trim().is_empty()).is_none()
            && oauth.metadata_str("projectId").is_none() {
            discover_project(state, connection_id, base, conn.proxy_url.as_deref(), &mut oauth).await
                .map_err(SubscriptionFailure::local)?;
        }
        let url = if provider == "codex" {
            shape_codex(&mut request, model);
            if base.ends_with("/responses") { base.to_string() } else { format!("{base}/responses") }
        } else {
            shape_antigravity(&mut request, model, &oauth, connection_id)
                .map_err(SubscriptionFailure::local)?;
            format!("{base}/v1internal:streamGenerateContent?alt=sse")
        };
        let token = oauth.access_token.as_deref().filter(|t| !t.trim().is_empty())
            .ok_or_else(|| SubscriptionFailure::local(
                ApiError::new(401, "Missing OAuth access token")))?;
        let mut headers = bearer_headers(token);
        headers.push(("content-type".into(), "application/json".into()));
        if provider == "codex" {
            let version = std::env::var("CODEX_CLIENT_VERSION").unwrap_or_else(|_| "0.165.0".into());
            headers.push(("accept".into(), "text/event-stream".into()));
            headers.push(("originator".into(), "codex_cli_rs".into()));
            headers.push(("version".into(), version.clone()));
            headers.push(("user-agent".into(), format!("codex_cli_rs/{version}")));
            if let Some(workspace) = oauth.metadata_str("workspaceId") {
                headers.push(("chatgpt-account-id".into(), workspace.to_string()));
            }
            if let Some(session) = request.get("prompt_cache_key").and_then(Value::as_str) {
                headers.push(("session_id".into(), session.to_string()));
            }
        } else if oauth.metadata_str("clientProfile") == Some("cli") {
            let version = std::env::var("ANTIGRAVITY_CLI_VERSION").unwrap_or_else(|_| "1.3.4".into());
            let os = if cfg!(target_os = "windows") { "windows" } else { std::env::consts::OS };
            let arch = if cfg!(target_arch = "x86_64") { "amd64" } else { std::env::consts::ARCH };
            // The official Go CLI negotiates SSE by ?alt=sse, not Accept.
            headers.push(("user-agent".into(),
                format!("antigravity/cli/{version} (aidev_client; os_type={os}; arch={arch}; auth_method=oauth)")));
        } else {
            let version = std::env::var("ANTIGRAVITY_CLIENT_VERSION").unwrap_or_else(|_| "2.5.5".into());
            headers.push(("accept".into(), "text/event-stream".into()));
            headers.push(("user-agent".into(), format!("antigravity/ide/{version} darwin/arm64")));
        }
        if !budget.try_take() {
            // The first dispatch is pre-checked by the caller, so reaching
            // here spent means the refresh retry has no slot: keep the
            // upstream's 401 verdict instead of inventing a gateway error.
            return Err(if attempt == 0 {
                let mut error = ApiError::new(503, "global attempt budget exhausted");
                error.code = "attempt_budget_exhausted".to_string();
                SubscriptionFailure::local(error)
            } else {
                SubscriptionFailure::dispatched(ApiError::new(401,
                    "OAuth account rejected; global attempt budget exhausted before refresh retry"))
            });
        }
        let response = dispatch(
            state, provider, connection_id, conn.proxy_url.as_deref(), &url,
            reqwest::Method::POST, headers,
            Some(Bytes::from(request.to_string())),
            state.effective_timeouts().request_ms,
            "Subscription upstream network error",
        ).await.map_err(|error| {
            if error.code == crate::upstream::egress::EGRESS_ERROR_CODE
                || error.code == "egress_throttle"
                || error.code == crate::upstream::executor::CONNECT_PHASE_CODE
            {
                SubscriptionFailure::local(error)
            } else {
                SubscriptionFailure::dispatched(error)
            }
        })?;
        if response.status().as_u16() == 401 && attempt == 0 {
            oauth = state.oauth.credentials(state, connection_id, Some(token)).await
                .map_err(SubscriptionFailure::local)?;
            continue;
        }
        if response.status().is_success() {
            return response.sniff_sse().await
                .map_err(|_| SubscriptionFailure::dispatched(
                    ApiError::new(502, "Subscription upstream read error")));
        }
        return Ok(response);
    }
    Err(SubscriptionFailure::dispatched(
        ApiError::new(401, "OAuth account rejected after refresh")))
}

/// Discover the authenticated account's live catalog using its native protocol.
/// Normalize IDs to OpenAI's listing shape for the shared metadata parser.
pub async fn discover_models(state: &Arc<AppState>, id: &str, base_url: &str) -> Result<Value, ApiError> {
    let mut oauth = state.oauth.credentials(state, id, None).await?;
    for attempt in 0..2 {
        let conn = state.provider_connections.get(id)
            .ok_or_else(|| ApiError::new(404, "OAuth account removed"))?;
        let base = base_url.trim_end_matches('/');
        let token = oauth.access_token.as_deref().filter(|t| !t.trim().is_empty())
            .ok_or_else(|| ApiError::new(401, "Missing OAuth access token"))?;
        let mut headers = bearer_headers(token);
        headers.push(("accept".into(), "application/json".into()));
        let (method, url, body) = if conn.provider == "codex" {
            let base = base.strip_suffix("/responses").unwrap_or(base);
            let version = std::env::var("CODEX_CLIENT_VERSION").unwrap_or_else(|_| "0.165.0".into());
            let mut url = reqwest::Url::parse(&format!("{base}/models"))
                .map_err(|_| ApiError::new(502, "Invalid subscription discovery URL"))?;
            url.query_pairs_mut().append_pair("client_version", &version);
            headers.push(("originator".into(), "codex_cli_rs".into()));
            headers.push(("version".into(), version.clone()));
            headers.push(("user-agent".into(), format!("codex_cli_rs/{version}")));
            if let Some(workspace) = oauth.metadata_str("workspaceId") {
                headers.push(("chatgpt-account-id".into(), workspace.to_string()));
            }
            (reqwest::Method::GET, url.to_string(), None)
        } else {
            let project = oauth.project_id.as_deref().or_else(|| oauth.metadata_str("projectId"))
                .filter(|p| !p.trim().is_empty() && *p != "__REQUIRES_GCP_PROJECT__");
            let body = project.map(|p| json!({"project":p})).unwrap_or_else(|| json!({}));
            headers.push(("content-type".into(), "application/json".into()));
            if oauth.metadata_str("clientProfile") == Some("cli") {
                let version = std::env::var("ANTIGRAVITY_CLI_VERSION").unwrap_or_else(|_| "1.3.4".into());
                let os = if cfg!(target_os = "windows") { "windows" } else { std::env::consts::OS };
                let arch = if cfg!(target_arch = "x86_64") { "amd64" } else { std::env::consts::ARCH };
                headers.push(("user-agent".into(),
                    format!("antigravity/cli/{version} (aidev_client; os_type={os}; arch={arch}; auth_method=oauth)")));
            } else {
                let version = std::env::var("ANTIGRAVITY_CLIENT_VERSION").unwrap_or_else(|_| "2.5.5".into());
                headers.push(("user-agent".into(), format!("antigravity/ide/{version} darwin/arm64")));
            }
            (reqwest::Method::POST,
             format!("{base}/v1internal:fetchAvailableModels"),
             Some(Bytes::from(body.to_string())))
        };
        let response = dispatch(
            state, &conn.provider, id, conn.proxy_url.as_deref(), &url,
            method, headers, body, 30_000,
            "Subscription model discovery network error",
        ).await?;
        if response.status().as_u16() == 401 && attempt == 0 {
            oauth = state.oauth.credentials(state, id, Some(token)).await?;
            continue;
        }
        if !response.status().is_success() {
            return Err(ApiError::new(502, format!("{} model discovery returned HTTP {}", conn.provider, response.status().as_u16())));
        }
        let text = response
            .text_capped(super::executor::MAX_CATALOG_BODY_BYTES)
            .await
            .map_err(|_| ApiError::new(502, "Invalid subscription model discovery JSON"))?;
        let body: Value = serde_json::from_str(&text)
            .map_err(|_| ApiError::new(502, "Invalid subscription model discovery JSON"))?;
        return normalize_discovery_models(&conn.provider, &body);
    }
    Err(ApiError::new(401, "OAuth model discovery rejected after refresh"))
}

fn normalize_discovery_models(provider: &str, body: &Value) -> Result<Value, ApiError> {
    let models = body.get("models").or_else(|| body.get("data")).unwrap_or(body);
    let mut data = Vec::new();
    if body.get("error").is_some() {
        return Err(ApiError::new(502, "Subscription discovery returned an error envelope"));
    }
    if let Some(items) = models.as_array() {
        for item in items {
            if provider == "codex" && item.get("supported_in_api").and_then(Value::as_bool) == Some(false) { continue; }
            let id = item.get("slug").or_else(|| item.get("id")).or_else(|| item.get("name")).and_then(Value::as_str);
            if let Some(id) = id.filter(|id| !id.trim().is_empty()) {
                let mut model = item.clone();
                model["id"] = json!(id.strip_prefix("models/").unwrap_or(id));
                data.push(model);
            }
        }
        if !items.is_empty() && data.is_empty() {
            return Err(ApiError::new(502, "Subscription catalog contained no usable model IDs"));
        }
    } else if provider == "antigravity" && body.get("models").is_some() && models.is_object() {
        for (id, item) in models.as_object().unwrap() {
            if id.trim().is_empty() || !item.is_object() { continue; }
            let mut model = item.clone();
            model["id"] = json!(id);
            data.push(model);
        }
    } else {
        return Err(ApiError::new(502, "Unrecognized subscription model catalog; existing models kept"));
    }
    Ok(json!({"data":data}))
}

/// Recover project assignment for existing accounts without fabricating IDs or
/// onboarding a new Google project. Manual-project accounts get a typed 422.
async fn discover_project(
    state: &Arc<AppState>, id: &str, base: &str, proxy: Option<&str>, oauth: &mut OAuthCredentials,
) -> Result<(), ApiError> {
    let platform = if cfg!(target_os = "windows") { 5 } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") { 2 } else { 1 }
    } else if cfg!(target_arch = "aarch64") { 4 } else { 3 };
    let token = oauth.access_token.as_deref().filter(|t| !t.trim().is_empty())
        .ok_or_else(|| ApiError::new(401, "Missing OAuth access token"))?;
    let mut headers = bearer_headers(token);
    headers.push(("content-type".into(), "application/json".into()));
    headers.push(("user-agent".into(), "google-api-nodejs-client/10.3.0".into()));
    headers.push(("x-goog-api-client".into(), "gl-node/22.21.1".into()));
    let body = json!({"metadata":{"ideType":9,"platform":platform,"pluginType":2}});
    let response = dispatch(
        state, "antigravity", id, proxy,
        &format!("{base}/v1internal:loadCodeAssist"),
        reqwest::Method::POST, headers,
        Some(Bytes::from(body.to_string())),
        state.effective_timeouts().request_ms,
        "Antigravity project discovery unavailable",
    ).await?;
    if !response.status().is_success() {
        return Err(ApiError::new(422, "Antigravity project discovery failed; configure projectId on this account"));
    }
    let text = response
        .text_capped(super::executor::MAX_CONTROL_BODY_BYTES)
        .await
        .map_err(|_| ApiError::new(502, "Invalid project discovery response"))?;
    let body: Value = serde_json::from_str(&text)
        .map_err(|_| ApiError::new(502, "Invalid project discovery response"))?;
    let project = body.get("cloudaicompanionProject").and_then(|p| p.as_str().or_else(|| p.get("id").and_then(Value::as_str)))
        .filter(|s| !s.trim().is_empty() && *s != "__REQUIRES_GCP_PROJECT__")
        .ok_or_else(|| ApiError::new(422, "Antigravity requires a Cloud Code project ID; configure projectId on this account"))?;
    *oauth = state
        .provider_connections
        .update_project(id, project.to_string())
        .map_err(|e| ApiError::new(500, format!("Cannot persist discovered Antigravity project: {e}")))?
        .ok_or_else(|| ApiError::new(500, "Cannot persist discovered Antigravity project"))?;
    Ok(())
}

#[cfg(test)]
mod antigravity_tool_config_tests {
    use super::shape_antigravity;
    use crate::oauth::OAuthCredentials;
    use serde_json::json;

    fn shaped_body(mut body: serde_json::Value) -> serde_json::Value {
        let oauth = OAuthCredentials {
            project_id: Some("proj".into()),
            ..Default::default()
        };
        shape_antigravity(&mut body, "gemini-3.1-pro-high", &oauth, "acct").unwrap();
        body["request"].clone()
    }

    fn shaped(tool_config: serde_json::Value) -> serde_json::Value {
        shaped_with(json!({"toolConfig": tool_config}))
    }

    /// Standard body (read/search/delete offered) plus the given
    /// top-level config keys, in whichever spellings.
    fn shaped_with(extra: serde_json::Value) -> serde_json::Value {
        let mut body = json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "tools": [{"functionDeclarations": [
                {"name": "read", "parameters": {"type": "object"}},
                {"name": "search", "parameters": {"type": "object"}},
                {"name": "delete", "parameters": {"type": "object"}}
            ]}]
        });
        if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                body.insert(key.clone(), value.clone());
            }
        }
        shaped_body(body)
    }

    fn declared(request: &serde_json::Value) -> Vec<&str> {
        request["tools"][0]["functionDeclarations"].as_array()
            .map(|a| a.iter().filter_map(|d| d["name"].as_str()).collect())
            .unwrap_or_default()
    }

    /// The VALIDATED overwrite used to discard allowedFunctionNames,
    /// re-enabling every excluded tool. Declarations are now pruned
    /// to the subset first, for both AUTO and ANY restrictions.
    #[test]
    fn allowed_subset_survives_validated_overwrite() {
        for mode in ["AUTO", "ANY"] {
            let request = shaped(json!({"functionCallingConfig": {
                "mode": mode, "allowedFunctionNames": ["read", "search"]}}));
            assert_eq!(declared(&request), ["read", "search"], "mode {mode}");
            assert_eq!(
                request["toolConfig"]["functionCallingConfig"]["mode"],
                "VALIDATED", "mode {mode}");
        }
    }

    /// An oversized allowedFunctionNames list is a restriction
    /// this lane will not scan quadratically per declaration:
    /// past the cap it fails closed like a malformed list.
    #[test]
    fn oversized_allowed_names_fail_closed() {
        let names: Vec<String> = (0..1025).map(|i| format!("tool{i}")).collect();
        let request = shaped(json!({"functionCallingConfig": {
            "mode": "ANY", "allowedFunctionNames": names}}));
        assert!(request.get("tools").is_none(), "{request}");
        assert_eq!(
            request["toolConfig"]["functionCallingConfig"]["mode"], "NONE",
            "{request}"
        );
        // At the cap the subset still works.
        let mut names: Vec<String> = (0..1023).map(|i| format!("tool{i}")).collect();
        names.push("read".into());
        let request = shaped(json!({"functionCallingConfig": {
            "mode": "ANY", "allowedFunctionNames": names}}));
        assert_eq!(declared(&request), ["read"], "{request}");
    }

    #[test]
    fn none_mode_is_not_overwritten() {
        let request = shaped(json!({"functionCallingConfig": {"mode": "NONE"}}));
        assert_eq!(request["toolConfig"]["functionCallingConfig"]["mode"], "NONE");
    }

    #[test]
    fn unrestricted_tools_keep_validated() {
        let request = shaped(json!({"functionCallingConfig": {"mode": "AUTO"}}));
        assert_eq!(declared(&request), ["read", "search", "delete"]);
        assert_eq!(request["toolConfig"]["functionCallingConfig"]["mode"], "VALIDATED");
    }

    /// A present-but-malformed restriction fails closed instead
    /// of laundering into unrestricted VALIDATED.
    #[test]
    fn malformed_restriction_fails_closed() {
        for cfg in [
            json!({"mode": "ANY", "allowedFunctionNames": [" "]}),
            json!({"mode": "ANY", "allowedFunctionNames": "read"}),
            json!({"mode": "ANY", "allowedFunctionNames": [123]}),
            json!({"mode": "ANY", "allowedFunctionNames": []}),
        ] {
            let request = shaped(json!({"functionCallingConfig": cfg}));
            assert!(request.get("tools").is_none(), "{request}");
            assert_eq!(
                request["toolConfig"]["functionCallingConfig"]["mode"], "NONE",
                "{request}"
            );
        }
        // Lowercase none is still a forbiddance, not VALIDATED,
        // and is forwarded in canonical case.
        let request = shaped(json!({"functionCallingConfig": {"mode": "none"}}));
        assert_eq!(
            request["toolConfig"]["functionCallingConfig"]["mode"],
            "NONE"
        );
    }

    /// A single malformed config slot fails closed too: requiring
    /// a second slot let `{toolConfig: "NONE"}` launder into
    /// unrestricted VALIDATED with every declaration callable.
    #[test]
    fn single_malformed_config_fails_closed() {
        for extra in [
            json!({"toolConfig": "NONE"}),
            json!({"toolConfig": 123}),
            json!({"toolConfig": ["NONE"]}),
            json!({"toolConfig": true}),
            json!({"tool_config": "NONE"}),
            json!({"toolConfig": {"functionCallingConfig": "NONE"}}),
            json!({"toolConfig": {"functionCallingConfig": {"mode": 123}}}),
            json!({"toolConfig": {"functionCallingConfig": {"mode": ["NONE"]}}}),
            json!({"toolConfig": {"functionCallingConfig": {"mode": ""}}}),
            json!({"toolConfig": {"functionCallingConfig": {"mode": " NONE "}}}),
            json!({"toolConfig": {"functionCallingConfig": {"mode": "DISABLED"}}}),
        ] {
            let request = shaped_with(extra.clone());
            assert!(request.get("tools").is_none(), "{extra} -> {request}");
            assert!(request.get("tool_config").is_none(), "{extra} -> {request}");
            assert_eq!(
                request["toolConfig"]["functionCallingConfig"]["mode"], "NONE",
                "{extra} -> {request}"
            );
        }
    }

    /// Dual declaration keys both prune, and a sibling built-in
    /// entry does not ride beside a restricted declaration group.
    #[test]
    fn dual_keys_and_sibling_builtin_prune() {
        let mut body = json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "tools": [{"functionDeclarations": [{"name": "read"}],
                       "function_declarations": [{"name": "delete"}],
                       "googleSearch": {}}],
            "toolConfig": {"functionCallingConfig": {
                "mode": "ANY", "allowedFunctionNames": ["read"]}}
        });
        let oauth = OAuthCredentials {
            project_id: Some("proj".into()),
            ..Default::default()
        };
        shape_antigravity(&mut body, "gemini-3.1-pro-high", &oauth, "acct").unwrap();
        let request = &body["request"];
        assert!(!request.to_string().contains("delete"), "{request}");
        assert!(!request.to_string().contains("googleSearch"), "{request}");
        assert_eq!(declared(request), ["read"]);
    }

    /// A subset naming nothing offered leaves no declarations and
    /// keeps the restriction instead of unrestricted chat.
    #[test]
    fn unoffered_subset_leaves_no_tools() {
        let request = shaped(json!({"functionCallingConfig": {
            "mode": "ANY", "allowedFunctionNames": ["ghost"]}}));
        assert!(request.get("tools").is_none(), "{request}");
        assert_eq!(request["toolConfig"]["functionCallingConfig"]["mode"], "ANY");
        assert_eq!(
            request["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"],
            json!(["ghost"])
        );
    }

    /// Both spellings present but contradictory on mode: reading
    /// only the first laundered the other's forbiddance, and the
    /// unread spelling was forwarded. Disagreement fails closed
    /// and only toolConfig survives.
    #[test]
    fn both_spellings_contradictory_mode_fails_closed() {
        for extra in [
            json!({
                "toolConfig": {"functionCallingConfig": {"mode": "AUTO"}},
                "tool_config": {"function_calling_config": {"mode": "NONE"}}
            }),
            json!({
                "toolConfig": {"functionCallingConfig": {"mode": "NONE"}},
                "tool_config": {"function_calling_config": {
                    "mode": "ANY", "allowed_function_names": ["read"]}}
            }),
            // Both inner spellings inside one toolConfig.
            json!({"toolConfig": {
                "functionCallingConfig": {"mode": "AUTO"},
                "function_calling_config": {"mode": "NONE"}
            }}),
            // Restricted in one spelling, unrestricted in the
            // other: present vs absent name list disagrees.
            json!({
                "toolConfig": {"functionCallingConfig": {
                    "mode": "ANY", "allowedFunctionNames": ["read"]}},
                "tool_config": {"function_calling_config": {"mode": "ANY"}}
            }),
        ] {
            let request = shaped_with(extra);
            assert!(request.get("tools").is_none(), "{request}");
            assert!(request.get("tool_config").is_none(), "{request}");
            assert_eq!(
                request["toolConfig"]["functionCallingConfig"]["mode"], "NONE",
                "{request}"
            );
            assert!(
                !request.to_string().contains("function_calling_config"),
                "{request}"
            );
            assert!(
                !request.to_string().contains("allowed_function_names"),
                "{request}"
            );
        }
    }

    /// Both spellings carrying name lists: agreeing lists (order
    /// aside) prune as one restriction; disagreeing lists fail
    /// closed instead of honouring whichever came first.
    #[test]
    fn both_spellings_name_lists() {
        let request = shaped_with(json!({
            "toolConfig": {"functionCallingConfig": {
                "mode": "ANY", "allowedFunctionNames": ["read", "search"]}},
            "tool_config": {"function_calling_config": {
                "mode": "ANY", "allowed_function_names": ["search", "read"]}}
        }));
        assert_eq!(declared(&request), ["read", "search"]);
        assert_eq!(
            request["toolConfig"]["functionCallingConfig"]["mode"],
            "VALIDATED"
        );
        assert!(request.get("tool_config").is_none(), "{request}");

        for extra in [
            json!({
                "toolConfig": {"functionCallingConfig": {
                    "mode": "ANY", "allowedFunctionNames": ["read"]}},
                "tool_config": {"function_calling_config": {
                    "mode": "ANY", "allowed_function_names": ["search"]}}
            }),
            // Both list spellings inside one functionCallingConfig.
            json!({"toolConfig": {"functionCallingConfig": {
                "mode": "ANY",
                "allowedFunctionNames": ["read"],
                "allowed_function_names": ["delete"]
            }}}),
        ] {
            let request = shaped_with(extra);
            assert!(request.get("tools").is_none(), "{request}");
            assert!(request.get("tool_config").is_none(), "{request}");
            assert_eq!(
                request["toolConfig"]["functionCallingConfig"]["mode"], "NONE",
                "{request}"
            );
        }
    }

    /// Snake-only config is read, removed, and forwarded only as
    /// canonical toolConfig — a snake-only NONE in particular
    /// must not ride along in a spelling the upstream may ignore
    /// while declarations stay callable.
    #[test]
    fn snake_only_config_canonicalizes() {
        for mode in ["NONE", "none"] {
            let request = shaped_with(json!({
                "tool_config": {"function_calling_config": {"mode": mode}}
            }));
            assert_eq!(
                request["toolConfig"]["functionCallingConfig"]["mode"], "NONE",
                "mode {mode}: {request}"
            );
            assert!(request.get("tool_config").is_none(), "{request}");
            assert_eq!(declared(&request), ["read", "search", "delete"]);
        }
        let request = shaped_with(json!({
            "tool_config": {"function_calling_config": {
                "mode": "ANY", "allowed_function_names": ["read"]}}
        }));
        assert_eq!(declared(&request), ["read"]);
        assert_eq!(
            request["toolConfig"]["functionCallingConfig"]["mode"],
            "VALIDATED"
        );
        assert!(request.get("tool_config").is_none(), "{request}");

        let request = shaped_with(json!({
            "tool_config": {"function_calling_config": {
                "mode": "ANY", "allowed_function_names": ["ghost"]}}
        }));
        assert!(request.get("tools").is_none(), "{request}");
        assert!(request.get("tool_config").is_none(), "{request}");
        assert_eq!(
            request["toolConfig"]["functionCallingConfig"]["mode"],
            "ANY"
        );
        assert_eq!(
            request["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"],
            json!(["ghost"]));
    }
}

#[cfg(test)]
mod shape_antigravity_budget_tests {
    use super::shape_antigravity;
    use crate::oauth::OAuthCredentials;
    use serde_json::{json, Value};

    fn count_objects(value: &Value) -> usize {
        match value {
            Value::Object(map) => 1 + map.values().map(count_objects).sum::<usize>(),
            Value::Array(items) => items.iter().map(count_objects).sum(),
            _ => 0,
        }
    }

    #[test]
    fn declarations_and_response_schema_share_one_budget() {
        // Second pass over already-expanded declarations: a fresh
        // allowance per declaration re-multiplied the aggregate.
        let declarations: Vec<Value> = (0..1024)
            .map(|i| json!({
                "name": format!("tool{i}"),
                "parameters": {"type": "object", "properties": {
                    "p0": {"$ref": "#"}, "p1": {"$ref": "#"}, "p2": {"$ref": "#"}
                }}
            }))
            .collect();
        let mut body = json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "tools": [{"functionDeclarations": declarations}],
            "generationConfig": {"responseSchema": {"type": "object", "properties": {
                "p0": {"$ref": "#"}, "p1": {"$ref": "#"}, "p2": {"$ref": "#"}
            }}}
        });
        let oauth = OAuthCredentials {
            project_id: Some("project".into()),
            ..Default::default()
        };
        shape_antigravity(&mut body, "gemini-3.1-pro-high", &oauth, "account").unwrap();
        let declarations = body["request"]["tools"][0]["functionDeclarations"]
            .as_array()
            .unwrap();
        assert_eq!(declarations.len(), 1024);
        assert_eq!(declarations[1023]["name"], "tool1023");
        assert!(count_objects(&body) <= 300_000, "objects {}", count_objects(&body));
        let bytes = serde_json::to_string(&body).unwrap().len();
        assert!(bytes <= 8_000_000, "bytes {bytes}");
    }
}
