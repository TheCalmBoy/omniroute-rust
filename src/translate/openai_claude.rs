//! `openai ⇄ claude` translation (parity: `open-sse/translator/openai-to-claude.ts`,
//! `open-sse/translator/claude-to-openai.ts` and their response counterparts).

use serde_json::{json, Value};

/// `claudeHelper.ts:762-775` — the Claude wire accepts only `[a-zA-Z0-9_-]` in
/// `tool_use.id` and `tool_result.tool_use_id`, so both sides of a replayed tool
/// call go through the same sanitiser and keep the same value. An absent or
/// empty id is passed through unchanged: minting one here would produce a
/// `tool_result` naming a call that never happened.
fn claude_wire_tool_id(raw: Option<&str>) -> Value {
    match raw {
        Some(id) if !id.is_empty() => {
            Value::String(crate::translate::schema_guard::sanitize_tool_id(Some(id)))
        }
        other => json!(other.unwrap_or("")),
    }
}

/// Clamp a numeric sampling parameter into the target dialect's range.
/// OpenAI accepts temperature 0..=2, Anthropic only 0..=1, so forwarding an
/// OpenAI client's 1.5 verbatim is a guaranteed Anthropic 400. Non-numeric
/// values are dropped rather than forwarded to a strict validator.
pub(crate) fn clamped_param(v: Option<&Value>, lo: f64, hi: f64) -> Option<Value> {
    let n = v.and_then(Value::as_f64).filter(|n| n.is_finite())?;
    Some(json!(n.clamp(lo, hi)))
}

/// Tool-call arguments as the object Anthropic/Gemini require in
/// `tool_use.input` / `functionCall.args`. Arguments may arrive as a JSON
/// string (the OpenAI wire form), as an already-parsed object (several
/// OpenAI-compatible providers and replayed transcripts), or as a JSON
/// scalar/array from a misbehaving model — the last is wrapped so the wire
/// stays valid and the payload is not silently lost.
pub(crate) fn tool_arguments_object(arguments: Option<&Value>) -> Value {
    let parsed = match arguments {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s)
            .unwrap_or_else(|_| json!({"_raw": s})),
        Some(v) => v.clone(),
        None => json!({}),
    };
    if parsed.is_object() {
        parsed
    } else {
        json!({"value": parsed})
    }
}

pub fn reasoning_budget_for_effort(effort: &str) -> i64 {
    match effort.to_ascii_lowercase().as_str() {
        "minimal" | "low" => 1_024,
        "medium" => 8_192,
        "high" => 32_768,
        "xhigh" | "max" => 65_536,
        _ => 1_024,
    }
}

// ---------- requests: claude → openai ----------

/// Convert an Anthropic Messages request body into an OpenAI Chat
/// Completions request body.
pub fn claude_request_to_openai(body: &Value) -> Value {
    let mut out = json!({
        "model": body.get("model").cloned().unwrap_or(json!("claude")),
    });
    // Upstream leaves the key absent when the client sent no cap
    // (claude-to-openai.ts:197-199); the policy only runs when one exists.
    let requested = body
        .get("max_tokens")
        .or_else(|| body.get("max_completion_tokens"))
        .or_else(|| body.get("max_output_tokens"));
    if requested.is_some_and(crate::translate::helpers::is_positive_cap) {
        out["max_tokens"] = json!(crate::translate::helpers::adjust_max_tokens(
            body,
            crate::translate::helpers::MaxTokensOptions {
                honor_explicit_cap: true
            },
        ));
    }
    if let Some(t) = clamped_param(body.get("temperature"), 0.0, 2.0) {
        out["temperature"] = t;
    }
    if let Some(p) = clamped_param(body.get("top_p"), 0.0, 1.0) {
        out["top_p"] = p;
    }
    if let Some(k) = body.get("top_k").and_then(Value::as_i64).filter(|k| *k > 0) {
        out["top_k"] = json!(k);
    }
    if let Some(v) = body.get("service_tier") {
        if !v.is_null() {
            out["service_tier"] = v.clone();
        }
    }
    // Structured output: Anthropic spells it output_config.format,
    // OpenAI response_format. Dropping it made a schema-constrained
    // request free-form on this lane.
    if let Some(format) = body.pointer("/output_config/format") {
        match format.get("type").and_then(Value::as_str) {
            Some("json_schema") => {
                out["response_format"] = json!({
                    "type": "json_schema",
                    "json_schema": {
                        "name": format.get("name").cloned().unwrap_or(json!("response")),
                        "schema": format.get("schema").cloned().unwrap_or(json!({"type": "object"})),
                        "strict": format.get("strict").cloned().unwrap_or(json!(true)),
                    }
                });
            }
            Some("json_object") => {
                out["response_format"] = json!({"type": "json_object"});
            }
            _ => {}
        }
    }
    for key in ["stop", "user", "metadata", "stream"] {
        if let Some(v) = body.get(key) {
            if !v.is_null() {
                out[key] = v.clone();
            }
        }
    }
    if let Some(ss) = body.get("stop_sequences") {
        out["stop"] = ss.clone();
    }
    if let Some(thinking) = body.get("thinking") {
        match thinking.get("type").and_then(|v| v.as_str()) {
            Some("enabled") => {
                let mut reasoning = json!({
                    "enabled": true,
                    "max_tokens": thinking.get("budget_tokens").cloned().unwrap_or(json!(1024)),
                });
                // Effort and budget are independent knobs; dropping
                // effort when a budget was present lost the depth ask.
                if let Some(effort) = body
                    .pointer("/output_config/effort")
                    .and_then(Value::as_str)
                {
                    reasoning["effort"] = json!(effort);
                    out["reasoning_effort"] = json!(effort);
                }
                out["reasoning"] = reasoning;
            }
            // Adaptive thinking (newer Claude models) carries its depth in
            // `output_config.effort`, not a token budget; dropping it turned
            // an explicit reasoning request into a plain completion.
            Some("adaptive") => {
                let mut reasoning = json!({"enabled": true});
                if let Some(effort) = body
                    .pointer("/output_config/effort")
                    .and_then(Value::as_str)
                {
                    reasoning["effort"] = json!(effort);
                    out["reasoning_effort"] = json!(effort);
                }
                out["reasoning"] = reasoning;
            }
            Some("disabled") => {
                out["reasoning"] = json!({"enabled": false});
                out["reasoning_effort"] = json!("none");
            }
            _ => {}
        }
    }

    let mut messages: Vec<Value> = Vec::new();

    // system (string | blocks)
    if let Some(sys) = body.get("system") {
        let text = flatten_content(sys);
        if !text.is_empty() {
            messages.push(json!({"role": "system", "content": text}));
        }
    }

    if let Some(arr) = body.get("messages").and_then(|m| m.as_array()) {
        for msg in arr {
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("user");
            let content = msg.get("content").cloned().unwrap_or(json!(""));
            match role {
                "user" => push_claude_user_to_openai(&mut messages, &content),
                "assistant" => push_claude_assistant_to_openai(&mut messages, &content),
                _ => push_claude_user_to_openai(&mut messages, &content),
            }
        }
    }
    out["messages"] = Value::Array(messages);

    // tools
    if let Some(tools) = body.get("tools").and_then(|t| t.as_array()) {
        let oai_tools: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                // Server/built-in tools (web_search_20250305, ...) carry a
                // versioned `type` and no input_schema. Rewriting one as a
                // schema-less custom function both loses the capability
                // and produces an invalid tool; forward it verbatim so a
                // lane that supports it keeps it and one that does not
                // rejects it loudly instead of silently degrading.
                if let Some(ty) = t.get("type").and_then(Value::as_str) {
                    if ty != "custom" && ty != "function" {
                        return Some(t.clone());
                    }
                }
                let name = t.get("name")?.as_str()?;
                let mut f = json!({"name": name});
                if let Some(d) = t.get("description") {
                    f["description"] = d.clone();
                }
                if let Some(s) = t.get("input_schema") {
                    f["parameters"] = crate::translate::helpers::coerce_tool_schema(s);
                }
                if let Some(strict) = t.get("strict") {
                    f["strict"] = strict.clone();
                }
                let mut tool = json!({"type": "function", "function": f});
                if let Some(cc) = t.get("cache_control") {
                    tool["cache_control"] = cc.clone();
                }
                Some(tool)
            })
            .collect();
        if !oai_tools.is_empty() {
            out["tools"] = Value::Array(oai_tools);
        }
    }
    if let Some(tc) = body.get("tool_choice") {
        let t = tc.get("type").and_then(|v| v.as_str()).unwrap_or("auto");
        let mapped = match t {
            "any" => json!("required"),
            "auto" => json!("auto"),
            "none" => json!("none"),
            "tool" => json!({"type": "function", "function": {"name": tc["name"].clone()}}),
            // A subset restriction sent to the Claude endpoint must
            // reach the downstream lane intact; rewriting it to auto
            // handed the model the full toolset.
            "allowed_tools" => tc.clone(),
            _ => json!("auto"),
        };
        out["tool_choice"] = mapped;
        if tc.get("disable_parallel_tool_use").and_then(Value::as_bool) == Some(true) {
            out["parallel_tool_calls"] = json!(false);
        }
    }

    // drop openai-incompatible keys already handled
    out
}

fn push_claude_user_to_openai(messages: &mut Vec<Value>, content: &Value) {
    match content {
        Value::String(s) => messages.push(json!({"role": "user", "content": s})),
        Value::Array(blocks) => {
            // group: text parts into a user message; tool_result blocks become
            // role:"tool" messages (openai tool results).
            let mut text_parts: Vec<Value> = Vec::new();
            for b in blocks {
                let btype = b.get("type").and_then(|t| t.as_str()).unwrap_or("");
                match btype {
                    "text" => {
                        text_parts.push(json!({"type": "text", "text": b["text"].clone()}));
                    }
                    "image" => {
                        // claude image block → openai image_url part
                        text_parts.push(json!({
                            "type": "image_url",
                            "image_url": claude_image_source_to_url(&b["source"]),
                        }));
                    }
                    "document" => {
                        text_parts.push(claude_document_to_openai_part(b));
                    }
                    "tool_result" => {
                        if !text_parts.is_empty() {
                            messages.push(json!({"role": "user", "content": text_parts.clone()}));
                            text_parts.clear();
                        }
                        let tool_use_id = b.get("tool_use_id").cloned().unwrap_or(json!(""));
                        let inner = b.get("content").cloned().unwrap_or(json!(""));
                        // `is_error` has no OpenAI field; without a marker the
                        // model reads a failed tool call as a successful
                        // result and builds on it. Image/document blocks in a
                        // tool result (screenshot tools) were flattened away
                        // entirely — keep them as content parts.
                        let is_error =
                            b.get("is_error").and_then(Value::as_bool) == Some(true);
                        let media: Vec<Value> = inner
                            .as_array()
                            .map(|blocks| {
                                blocks
                                    .iter()
                                    .filter_map(|blk| {
                                        match blk.get("type").and_then(Value::as_str) {
                                            Some("image") => Some(json!({
                                                "type": "image_url",
                                                "image_url": claude_image_source_to_url(&blk["source"]),
                                            })),
                                            Some("document") => {
                                                Some(claude_document_to_openai_part(blk))
                                            }
                                            _ => None,
                                        }
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let text = flatten_content(&inner);
                        let text = if is_error && !text.is_empty() {
                            format!("[tool error] {text}")
                        } else if is_error {
                            "[tool error]".to_string()
                        } else {
                            text
                        };
                        let content = if media.is_empty() {
                            json!(text)
                        } else {
                            let mut parts = vec![json!({"type": "text", "text": text})];
                            parts.extend(media);
                            Value::Array(parts)
                        };
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": tool_use_id,
                            "content": content,
                        }));
                    }
                    _ => text_parts.push(json!({"type": "text", "text": flatten_content(b)})),
                }
            }
            if !text_parts.is_empty() {
                messages.push(json!({"role": "user", "content": text_parts}));
            }
        }
        other => messages.push(json!({"role": "user", "content": other.clone()})),
    }
}

fn push_claude_assistant_to_openai(messages: &mut Vec<Value>, content: &Value) {
    match content {
        Value::String(s) => messages.push(json!({"role": "assistant", "content": s})),
        Value::Array(blocks) => {
            let mut text_parts: Vec<Value> = Vec::new();
            let mut tool_calls: Vec<Value> = Vec::new();
            let mut reasoning_parts: Vec<String> = Vec::new();
            for b in blocks {
                let btype = b.get("type").and_then(|t| t.as_str()).unwrap_or("");
                match btype {
                    "text" => text_parts.push(json!({"type": "text", "text": b.get("text").cloned().unwrap_or(json!(""))})),
                    "tool_use" => {
                        let arguments = match b.get("input") {
                            Some(v @ Value::Object(_)) => v.to_string(),
                            Some(v @ Value::String(_)) => v.as_str().unwrap_or("{}").to_string(),
                            _ => "{}".to_string(),
                        };
                        tool_calls.push(json!({
                            "id": b.get("id").cloned().unwrap_or(json!("call_0")),
                            "type": "function",
                            "function": {"name": b.get("name").cloned().unwrap_or(json!("")), "arguments": arguments}
                        }));
                    }
                    "thinking" => {
                        if let Some(text) = b.get("thinking").and_then(|v| v.as_str()) {
                            reasoning_parts.push(text.to_string());
                        }
                    }
                    "redacted_thinking" => {}
                    _ => text_parts.push(json!({"type": "text", "text": flatten_content(b)})),
                }
            }
            let mut msg = json!({"role": "assistant"});
            if !text_parts.is_empty() {
                if text_parts.len() == 1 {
                    msg["content"] = text_parts[0]["text"].clone();
                } else {
                    msg["content"] = Value::Array(text_parts);
                }
            }
            if !tool_calls.is_empty() {
                msg["tool_calls"] = Value::Array(tool_calls);
            }
            if !reasoning_parts.is_empty() {
                msg["reasoning_content"] = json!(reasoning_parts.join(""));
            }
            messages.push(msg);
        }
        other => messages.push(json!({"role": "assistant", "content": other.clone()})),
    }
}

/// Convert an openai `image_url` URL into a claude image block: `data:` URLs
/// become base64 sources; http(s) URLs become url sources.
pub fn openai_image_to_claude_block(url: &str) -> Value {
    if let Some(rest) = url.strip_prefix("data:") {
        if let Some(sep) = rest.find(";base64,") {
            let media = &rest[..sep];
            let data = &rest[sep + ";base64,".len()..];
            return json!({
                "type": "image",
                "source": {"type": "base64", "media_type": media, "data": data}
            });
        }
    }
    json!({"type": "image", "source": {"type": "url", "url": url}})
}

fn claude_image_source_to_url(src: &Value) -> Value {
    let stype = src.get("type").and_then(|t| t.as_str()).unwrap_or("url");
    match stype {
        "base64" => {
            let media = src
                .get("media_type")
                .and_then(|m| m.as_str())
                .unwrap_or("image/png");
            let data = src.get("data").and_then(|d| d.as_str()).unwrap_or("");
            json!({"url": format!("data:{media};base64,{data}")})
        }
        "file" => json!({"url": "", "file_id": src.get("file_id").cloned().unwrap_or(json!(""))}),
        _ => json!({"url": src.get("url").cloned().unwrap_or(json!(""))}),
    }
}

fn claude_document_to_openai_part(block: &Value) -> Value {
    let source = block.get("source").cloned().unwrap_or(json!({}));
    let title = block
        .get("title")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty());
    match source.get("type").and_then(Value::as_str).unwrap_or("url") {
        "base64" => {
            let media = source
                .get("media_type")
                .and_then(Value::as_str)
                .unwrap_or("application/pdf");
            let data = source.get("data").and_then(Value::as_str).unwrap_or("");
            let filename = title.unwrap_or(if media == "application/pdf" {
                "document.pdf"
            } else {
                "document"
            });
            json!({"type": "file", "file": {"filename": filename, "file_data": format!("data:{media};base64,{data}")}})
        }
        // Plain-text document: the text IS the content; an empty
        // file_url silently deleted it.
        "text" => {
            let data = source.get("data").and_then(Value::as_str).unwrap_or("");
            let text = match title {
                Some(t) => format!("[document: {t}]\n{data}"),
                None => data.to_string(),
            };
            json!({"type": "text", "text": text})
        }
        "file" => {
            json!({"type": "file", "file": {"filename": title.unwrap_or("document"), "file_id": source.get("file_id").cloned().unwrap_or(json!(""))}})
        }
        _ => {
            json!({"type": "file", "file": {"filename": title.unwrap_or("document.pdf"), "file_url": source.get("url").cloned().unwrap_or(json!(""))}})
        }
    }
}

fn openai_file_to_claude_block(part: &Value) -> Option<Value> {
    let file = part.get("file").unwrap_or(part);
    let data = file
        .get("file_data")
        .or_else(|| file.get("file_data_url"))
        .and_then(Value::as_str);
    if let Some(value) = data {
        if let Some(rest) = value.strip_prefix("data:") {
            if let Some(sep) = rest.find(";base64,") {
                return Some(json!({
                    "type": "document",
                    "source": {"type": "base64", "media_type": &rest[..sep], "data": &rest[sep + ";base64,".len()..]}
                }));
            }
        }
    }
    if let Some(file_id) = file.get("file_id").and_then(Value::as_str).filter(|v| !v.is_empty()) {
        return Some(json!({"type": "document", "source": {"type": "file", "file_id": file_id}}));
    }
    let url = file
        .get("file_url")
        .or_else(|| file.get("url"))
        .and_then(Value::as_str)?;
    Some(json!({"type": "document", "source": {"type": "url", "url": url}}))
}

/// Flatten claude content (string | blocks array) into plain text.
pub fn flatten_content(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| match b.get("type").and_then(|t| t.as_str()) {
                Some("text") => b.get("text").and_then(|t| t.as_str()).map(str::to_string),
                _ => b.get("text").and_then(|t| t.as_str()).map(str::to_string),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_) => {
            if let Some(text) = v.get("text").and_then(|t| t.as_str()) {
                return text.to_string();
            }
            // Server-tool results (web_search_tool_result & kin) carry
            // a content array of titled links, no text field: flatten
            // to title/url lines instead of dropping the result.
            match v.get("content") {
                Some(Value::Array(items)) => items
                    .iter()
                    .filter_map(|item| {
                        let title = item.get("title").and_then(|t| t.as_str());
                        let url = item.get("url").and_then(|t| t.as_str());
                        let text = item.get("text").and_then(|t| t.as_str());
                        match (title, url, text) {
                            (Some(t), Some(u), _) => Some(format!("{t} ({u})")),
                            (_, Some(u), _) => Some(u.to_string()),
                            (_, _, Some(t)) => Some(t.to_string()),
                            _ => None,
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                Some(other) => flatten_content(other),
                None => String::new(),
            }
        }
        _ => String::new(),
    }
}

// ---------- responses: openai (JSON) → claude (JSON) ----------

pub fn openai_response_to_claude(oai: &Value, model: &str) -> Value {
    let choice = oai
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|c| c.first())
        .cloned()
        .unwrap_or(json!({}));
    let message = choice.get("message").cloned().unwrap_or(json!({}));
    let mut blocks: Vec<Value> = Vec::new();
    if let Some(reasoning) = message
        .get("reasoning_content")
        .or_else(|| message.get("reasoning"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
    {
        blocks.push(json!({"type": "thinking", "thinking": reasoning}));
    }
    if let Some(refusal) = message
        .get("refusal")
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
    {
        blocks.push(json!({"type": "text", "text": refusal}));
    }
    if let Some(text) = message.get("content").and_then(|c| c.as_str()) {
        if !text.is_empty() {
            blocks.push(json!({"type": "text", "text": text}));
        }
    } else if let Some(parts) = message.get("content").and_then(|c| c.as_array()) {
        blocks.extend(openai_parts_to_claude_blocks(parts));
    }
    if let Some(tcs) = message.get("tool_calls").and_then(|t| t.as_array()) {
        for tc in tcs {
            let f = tc.get("function").cloned().unwrap_or(json!({}));
            let input = tool_arguments_object(f.get("arguments"));
            blocks.push(json!({
                "type": "tool_use",
                // Anthropic accepts `[a-zA-Z0-9_-]` in `tool_use.id` only
                // (`sanitizeToolId`, schemaCoercion.ts:522-526); OpenAI-style
                // ids such as `call.abc:123` are rejected by strict validators.
                "id": crate::translate::schema_guard::sanitize_tool_id(
                    tc.get("id").and_then(|i| i.as_str())
                ),
                "name": f.get("name").cloned().unwrap_or(json!("")),
                "input": input,
            }));
        }
    }
    if blocks.is_empty() {
        blocks.push(json!({"type": "text", "text": ""}));
    }
    let finish = choice
        .get("finish_reason")
        .and_then(|f| f.as_str())
        .unwrap_or("stop");
    // Some OpenAI-compatible providers emit tool calls with
    // finish_reason "stop"; Anthropic clients key on stop_reason, so a
    // tool_use block must not be reported as end_turn or the call is lost.
    let has_tool_use = blocks
        .iter()
        .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"));
    let stop_reason = if has_tool_use && finish == "stop" {
        "tool_use"
    } else {
        finish_reason_to_claude_stop(finish)
    };
    let usage = oai.get("usage").cloned().unwrap_or(json!({}));
    // OpenAI prompt_tokens includes cached tokens; Anthropic input_tokens
    // excludes cache reads. Split them back out when the detail is present.
    let prompt_tokens = usage
        .get("prompt_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let cached_tokens = usage
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .clamp(0, prompt_tokens.max(0));
    let cache_write_tokens = usage
        .pointer("/prompt_tokens_details/cache_creation_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .clamp(0, (prompt_tokens - cached_tokens).max(0));
    let mut claude_usage = json!({
        "input_tokens": prompt_tokens - cached_tokens - cache_write_tokens,
        "output_tokens": usage.get("completion_tokens").cloned().unwrap_or(json!(0)),
    });
    if cached_tokens > 0 {
        claude_usage["cache_read_input_tokens"] = json!(cached_tokens);
    }
    if cache_write_tokens > 0 {
        claude_usage["cache_creation_input_tokens"] = json!(cache_write_tokens);
    }
    let id = oai
        .get("id")
        .and_then(|i| i.as_str())
        .unwrap_or("chatcmpl-omniroute");
    let msg_id = if id.starts_with("msg_") {
        id.to_string()
    } else {
        format!("msg_{}", id.trim_start_matches("chatcmpl-"))
    };
    json!({
        "id": msg_id,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": blocks,
        "stop_reason": stop_reason,
        "stop_sequence": choice.get("stop_sequence").cloned().unwrap_or(Value::Null),
        "usage": claude_usage
    })
}

pub fn finish_reason_to_claude_stop(finish: &str) -> &'static str {
    match finish {
        "stop" => "end_turn",
        "length" => "max_tokens",
        "tool_calls" | "function_call" => "tool_use",
        "content_filter" => "refusal",
        // Unknown-but-benign upstream stop reasons are not safety
        // refusals; mapping them to refusal trips SDK refusal paths.
        _ => "end_turn",
    }
}

pub fn claude_stop_to_finish_reason(stop: &str) -> &'static str {
    match stop {
        "end_turn" | "stop_sequence" | "pause_turn" => "stop",
        // The model ran out of context window mid-turn: that is a length
        // truncation, not a clean stop the client should accept as final.
        "max_tokens" | "model_context_window_exceeded" => "length",
        "tool_use" => "tool_calls",
        "refusal" => "content_filter",
        _ => "stop",
    }
}

/// Anthropic-native content blocks an OpenAI-shaped client may replay
/// verbatim (server-tool and MCP turns, container uploads). On a
/// Claude wire they are forwarded as-is; flattening them to text
/// silently emptied the block.
fn is_claude_native_block(ptype: &str) -> bool {
    matches!(
        ptype,
        "tool_use"
            | "server_tool_use"
            | "tool_result"
            | "web_search_tool_result"
            | "web_fetch_tool_result"
            | "code_execution_tool_result"
            | "bash_code_execution_tool_result"
            | "text_editor_code_execution_tool_result"
            | "tool_search_tool_result"
            | "mcp_tool_use"
            | "mcp_tool_result"
            | "container_upload"
            | "search_result"
    )
}

/// OpenAI content parts → Anthropic content blocks. Shared by user turns and
/// tool results: a tool result carrying an `image_url` part used to be
/// forwarded verbatim inside `tool_result.content`, which Anthropic rejects.
/// Responses-API spellings (`input_text`/`input_image`) appear in replayed
/// histories and are accepted too. Empty text blocks are dropped —
/// Anthropic rejects them ("text content blocks must be non-empty").
fn openai_parts_to_claude_blocks(parts: &[Value]) -> Vec<Value> {
    let mut blocks: Vec<Value> = Vec::new();
    for p in parts {
        let ptype = p.get("type").and_then(|t| t.as_str()).unwrap_or("text");
        match ptype {
            "text" | "input_text" | "output_text" => {
                if let Some(text) = p.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        let mut block = json!({"type": "text", "text": text});
                        if let Some(cc) = p.get("cache_control") {
                            block["cache_control"] = cc.clone();
                        }
                        blocks.push(block);
                    }
                }
            }
            "image_url" => {
                let url = p
                    .pointer("/image_url/url")
                    .or_else(|| p.get("image_url"))
                    .and_then(|u| u.as_str())
                    .unwrap_or("");
                if !url.is_empty() {
                    let mut block = openai_image_to_claude_block(url);
                    if let Some(cc) = p.get("cache_control") {
                        block["cache_control"] = cc.clone();
                    }
                    blocks.push(block);
                }
            }
            "input_image" => {
                let url = p
                    .get("image_url")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !url.is_empty() {
                    let mut block = openai_image_to_claude_block(url);
                    if let Some(cc) = p.get("cache_control") {
                        block["cache_control"] = cc.clone();
                    }
                    blocks.push(block);
                }
            }
            "file" | "input_file" => {
                if let Some(mut block) = openai_file_to_claude_block(p) {
                    if let Some(cc) = p.get("cache_control") {
                        block["cache_control"] = cc.clone();
                    }
                    blocks.push(block);
                }
            }
            _ if is_claude_native_block(ptype) => blocks.push(p.clone()),
            _ => {
                let text = flatten_content(p);
                if !text.is_empty() {
                    blocks.push(json!({"type": "text", "text": text}));
                }
            }
        }
    }
    blocks
}

// ---------- requests: openai → claude ----------

/// Convert an OpenAI Chat Completions request body into an Anthropic Messages
/// request body.
pub fn openai_request_to_claude(body: &Value) -> Value {
    // maxTokensHelper.ts:18-35 — Anthropic requires `max_tokens`, so the policy
    // always produces one (default 64000, no tool floor when the client was
    // explicit).
    let max_tokens = crate::translate::helpers::adjust_max_tokens(
        body,
        crate::translate::helpers::MaxTokensOptions {
            honor_explicit_cap: true,
        },
    );
    let mut out = json!({
        "model": body.get("model").cloned().unwrap_or(json!("claude")),
        "max_tokens": max_tokens,
    });
    // Anthropic's ranges are narrower than OpenAI's (temperature 0..=1);
    // an OpenAI client at 1.5 was forwarded verbatim and 400'd.
    if let Some(t) = clamped_param(body.get("temperature"), 0.0, 1.0) {
        out["temperature"] = t;
    }
    if let Some(p) = clamped_param(body.get("top_p"), 0.0, 1.0) {
        out["top_p"] = p;
    }
    if let Some(k) = body.get("top_k").and_then(Value::as_i64).filter(|k| *k > 0) {
        out["top_k"] = json!(k);
    }
    // Anthropic metadata accepts only `user_id`, and there is no top-level
    // `user` field: forwarding either verbatim is a validation error on the
    // strict API. Map `user` into metadata.user_id instead.
    let mut metadata = json!({});
    if let Some(uid) = body.pointer("/metadata/user_id").and_then(Value::as_str) {
        metadata["user_id"] = json!(uid);
    } else if let Some(user) = body.get("user").and_then(Value::as_str) {
        metadata["user_id"] = json!(user);
    }
    if metadata.get("user_id").is_some() {
        out["metadata"] = metadata;
    }
    if let Some(stop) = body.get("stop") {
        // Anthropic rejects empty stop sequences; OpenAI clients do send
        // `stop: [""]` / `stop: ""` as a no-op spelling.
        let seqs: Vec<Value> = match stop {
            Value::String(s) if !s.is_empty() => vec![json!(s)],
            Value::Array(a) => a
                .iter()
                .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                .cloned()
                .collect(),
            _ => Vec::new(),
        };
        if !seqs.is_empty() {
            out["stop_sequences"] = Value::Array(seqs);
        }
    }
    // OpenAI-compatible clients use reasoning fields. Anthropic needs an
    // explicit thinking block, so preserve the intent when routing to Claude.
    //
    // The budget is clamped to the request's own `max_tokens`: Anthropic
    // refuses a body whose `thinking.budget_tokens` exceeds `max_tokens`
    // (an effort-derived budget of 8192 against a default 4096 was a
    // guaranteed 400).
    let effort_none = body
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("none"))
        || body
            .pointer("/reasoning/effort")
            .and_then(Value::as_str)
            .is_some_and(|e| e.eq_ignore_ascii_case("none"));
    if effort_none
        || body
            .pointer("/reasoning/enabled")
            .and_then(Value::as_bool)
            == Some(false)
    {
        // "none" used to fall through to the default 1024-token thinking
        // budget: asking for no reasoning switched reasoning on.
        out["thinking"] = json!({"type": "disabled"});
    } else if let Some(reasoning) = body.get("reasoning") {
        if reasoning
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
        {
            let budget = reasoning
                .get("max_tokens")
                .cloned()
                .or_else(|| body.get("reasoning_budget").cloned())
                .or_else(|| {
                    reasoning
                        .get("effort")
                        .and_then(Value::as_str)
                        .map(|e| json!(reasoning_budget_for_effort(e)))
                })
                .or_else(|| body.get("max_completion_tokens").cloned())
                .unwrap_or(json!(1024));
            out["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
        }
    } else if body.get("reasoning_effort").is_some() {
        let budget = body
            .get("reasoning_budget")
            .cloned()
            .or_else(|| {
                body.get("reasoning_effort")
                    .and_then(Value::as_str)
                    .map(|e| json!(reasoning_budget_for_effort(e)))
            })
            .unwrap_or(json!(1024));
        out["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
    }
    // One clamp for both branches, so the invariant cannot drift between them.
    // Source the cap from the policy result — no bare 4096.
    let cap = out
        .get("max_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(1)
        .max(1);
    // thinkingBudget.ts:78-104 — if the squeezed budget leaves no room for
    // reasoning, drop `thinking` entirely and keep the caller's cap.
    // Anthropic requires budget_tokens < max_tokens (strictly) and
    // >= 1024; budget == cap is a guaranteed upstream 400.
    let drop_thinking = out
        .get("thinking")
        .filter(|t| t.get("type").and_then(Value::as_str) == Some("enabled"))
        .and_then(|t| t.get("budget_tokens").and_then(Value::as_i64))
        .is_some_and(|budget| budget.min(cap.saturating_sub(1)) < 1024);
    if drop_thinking {
        if let Some(map) = out.as_object_mut() {
            map.remove("thinking");
        }
    } else if let Some(thinking) = out.get_mut("thinking") {
        if thinking.get("type").and_then(Value::as_str) == Some("enabled") {
            if let Some(budget) = thinking.get("budget_tokens").and_then(Value::as_i64) {
                thinking["budget_tokens"] = json!(budget.min(cap.saturating_sub(1)));
            }
        }
    }

    let mut system_parts: Vec<String> = Vec::new();
    let mut system_blocks: Vec<Value> = Vec::new();
    let has_both_instruction_roles = body
        .get("messages")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            let has = |r: &str| arr.iter().any(|m| m.get("role").and_then(Value::as_str) == Some(r));
            has("system") && has("developer")
        });
    let mut messages: Vec<Value> = Vec::new();
    if let Some(arr) = body.get("messages").and_then(|m| m.as_array()) {
        for msg in arr {
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("user");
            match role {
                "system" | "developer" => {
                    // Preserve cache_control breakpoints: flattening the
                    // system prompt to a string dropped every prompt-cache
                    // marker an OpenAI-shaped client placed on it.
                    if let Some(parts) = msg.get("content").and_then(Value::as_array) {
                        for part in parts {
                            if let Some(text) = part.get("text").and_then(Value::as_str) {
                                if !text.is_empty() {
                                    let mut block = json!({"type": "text", "text": text});
                                    if let Some(cc) = part.get("cache_control") {
                                        block["cache_control"] = cc.clone();
                                    }
                                    system_blocks.push(block);
                                }
                            }
                        }
                    }
                    if let Some(cc) = msg.get("cache_control") {
                        if let Some(last) = system_blocks.last_mut() {
                            last["cache_control"] = cc.clone();
                        }
                    }
                    let text = flatten_content(
                        &msg.get("content").cloned().unwrap_or(json!("")),
                    );
                    if !text.is_empty() {
                        if has_both_instruction_roles && role == "developer" {
                            system_parts.push(format!("[developer]\n{text}"));
                        } else {
                            system_parts.push(text);
                        }
                    }
                }
                "tool" | "function" => {
                    // Legacy `role: "function"` names the tool instead of
                    // carrying a call id; mint the same deterministic id the
                    // assistant `function_call` arm below uses.
                    let call_id = msg
                        .get("tool_call_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| {
                            msg.get("name")
                                .and_then(Value::as_str)
                                .map(|n| format!("call_{n}"))
                        });
                    let inner = msg.get("content").cloned().unwrap_or(json!(""));
                    let content = match &inner {
                        Value::Array(parts) => {
                            Value::Array(openai_parts_to_claude_blocks(parts))
                        }
                        other => other.clone(),
                    };
                    let mut block = json!({"type": "tool_result", "tool_use_id": claude_wire_tool_id(call_id.as_deref()), "content": content});
                    if msg.get("is_error").and_then(Value::as_bool) == Some(true) {
                        block["is_error"] = json!(true);
                    }
                    // Anthropic requires every tool_result for one
                    // assistant turn in a SINGLE user message; splitting
                    // parallel results across consecutive user messages
                    // is rejected by the real API.
                    let coalesce = messages.last().is_some_and(|m| {
                        m.get("role").and_then(Value::as_str) == Some("user")
                            && m.get("content")
                                .and_then(Value::as_array)
                                .is_some_and(|blocks| {
                                    !blocks.is_empty()
                                        && blocks.iter().all(|b| {
                                            b.get("type").and_then(Value::as_str)
                                                == Some("tool_result")
                                        })
                                })
                    });
                    if coalesce {
                        if let Some(blocks) = messages
                            .last_mut()
                            .and_then(|m| m.get_mut("content"))
                            .and_then(Value::as_array_mut)
                        {
                            blocks.push(block);
                        }
                    } else {
                        messages.push(json!({
                            "role": "user",
                            "content": [block],
                        }));
                    }
                }
                "assistant" => {
                    let mut blocks: Vec<Value> = Vec::new();
                    if let Some(reasoning) = msg
                        .get("reasoning_content")
                        .or_else(|| msg.get("reasoning"))
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                    {
                        blocks.push(json!({"type": "thinking", "thinking": reasoning}));
                    }
                    if let Some(name) = msg.get("name").and_then(Value::as_str).filter(|v| !v.is_empty()) {
                        blocks.push(json!({"type": "text", "text": format!("[{name}]")}));
                    }
                    match msg.get("content") {
                        Some(Value::String(s)) if !s.is_empty() => {
                            blocks.push(json!({"type": "text", "text": s}))
                        }
                        Some(Value::Array(parts)) => {
                            for p in parts {
                                let ptype =
                                    p.get("type").and_then(|t| t.as_str()).unwrap_or("");
                                if matches!(ptype, "text" | "output_text" | "refusal") {
                                    if let Some(text) =
                                        p.get("text").and_then(Value::as_str)
                                    {
                                        if !text.is_empty() {
                                            blocks.push(
                                                json!({"type": "text", "text": text}),
                                            );
                                        }
                                    }
                                } else if is_claude_native_block(ptype)
                                    || (ptype == "thinking"
                                        && p.get("signature")
                                            .and_then(Value::as_str)
                                            .is_some_and(|t| !t.is_empty()))
                                    || ptype == "redacted_thinking"
                                {
                                    // Server-tool/MCP turns live in the
                                    // assistant message on Anthropic;
                                    // dropping them rewrote history.
                                    // A tool_use already spelled as
                                    // tool_calls must not duplicate.
                                    let dup = ptype == "tool_use"
                                        && p.get("id").and_then(Value::as_str).is_some_and(
                                            |id| {
                                                msg.get("tool_calls")
                                                    .and_then(Value::as_array)
                                                    .is_some_and(|tcs| {
                                                        tcs.iter().any(|tc| {
                                                            tc.get("id")
                                                                .and_then(Value::as_str)
                                                                == Some(id)
                                                        })
                                                    })
                                            },
                                        );
                                    if !dup {
                                        blocks.push(p.clone());
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                    if let Some(tcs) = msg.get("tool_calls").and_then(|t| t.as_array()) {
                        for tc in tcs {
                            let f = tc.get("function").cloned().unwrap_or(json!({}));
                            blocks.push(json!({
                                "type": "tool_use",
                                // Same sanitiser as the tool_result below, so a
                                // replayed call and its result keep one id.
                                "id": claude_wire_tool_id(tc.get("id").and_then(|i| i.as_str())),
                                "name": f.get("name").cloned().unwrap_or(json!("")),
                                "input": tool_arguments_object(f.get("arguments")),
                            }));
                        }
                    }
                    // Legacy single `function_call` (pre-tool_calls clients).
                    if let Some(fc) = msg.get("function_call") {
                        let name = fc.get("name").and_then(Value::as_str).unwrap_or("");
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": claude_wire_tool_id(Some(&format!("call_{name}"))),
                            "name": name,
                            "input": tool_arguments_object(fc.get("arguments")),
                        }));
                    }
                    // An assistant turn with no surviving blocks (null
                    // content, no calls) is an empty content array, which
                    // Anthropic rejects; the turn carries nothing anyway.
                    if !blocks.is_empty() {
                        messages.push(json!({"role": "assistant", "content": blocks}));
                    }
                }
                _ => match msg.get("content") {
                    Some(Value::String(s)) => {
                        let text = match msg.get("name").and_then(Value::as_str).filter(|v| !v.is_empty()) {
                            Some(name) => format!("[{name}] {s}"),
                            None => s.clone(),
                        };
                        messages.push(json!({"role": "user", "content": text}))
                    }
                    Some(Value::Array(parts)) => {
                        let mut blocks = openai_parts_to_claude_blocks(parts);
                        if let Some(name) = msg.get("name").and_then(Value::as_str).filter(|v| !v.is_empty()) {
                            blocks.insert(0, json!({"type": "text", "text": format!("[{name}]")}));
                        }
                        if !blocks.is_empty() {
                            messages.push(json!({"role": "user", "content": blocks}));
                        }
                    }
                    other => messages.push(
                        json!({"role": "user", "content": other.cloned().unwrap_or(json!(""))}),
                    ),
                },
            }
        }
    }
    if system_blocks.iter().any(|b| b.get("cache_control").is_some()) {
        out["system"] = Value::Array(system_blocks);
    } else if !system_parts.is_empty() {
        out["system"] = Value::String(system_parts.join("\n"));
    }
    out["messages"] = Value::Array(messages);

    // `allowed_tools` restricts the model to a named subset. Anthropic
    // has no subset spelling, so the subset is enforced by pruning the
    // offered tools: mapping it to `any` over the full toolset (the old
    // behaviour) let the model call exactly the tools the client had
    // excluded. Matching is kind-aware: a function subset entry must
    // not keep a same-named server/custom tool (or vice versa) — the
    // client restricted to one kind, the other is an excluded
    // capability. Server entries match by type, plus name when given;
    // a name-only entry (no type) matches function/custom by name.
    // Blank names/types name nothing and never shadow a real nested
    // name or a server type (validation accepts either spelling).
    // Entries collect into a hash set (duplicates collapse) so
    // matching an offered tool is a few lookups, never a scan of
    // the whole subset per tool.
    #[derive(PartialEq, Eq, Hash)]
    enum AllowedTool {
        Function(String),
        Custom(String),
        Named(String),
        Server { ty: String, name: Option<String> },
    }
    fn nonblank(v: Option<&Value>) -> Option<String> {
        v.and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    }
    let allowed_tools: Option<std::collections::HashSet<AllowedTool>> = body
        .get("tool_choice")
        .filter(|tc| tc.get("type").and_then(Value::as_str) == Some("allowed_tools"))
        .map(|tc| {
            tc.get("tools")
                .and_then(Value::as_array)
                .map(|tools| {
                    tools
                        .iter()
                        .filter_map(|t| {
                            // Every name spelling present must
                            // agree, and any of them can name the
                            // entry: reading only the flat name for
                            // a server entry widened
                            // `{type:web_search,function:{name:other}}`
                            // to every server tool of that type, and
                            // resolving a disagreeing entry
                            // flat-first named a tool it was
                            // ambiguous about. A disagreeing entry
                            // names nothing (a server entry does not
                            // fall back to type-only).
                            let mut spellings = [
                                t.get("name"),
                                t.pointer("/function/name"),
                                t.pointer("/custom/name"),
                            ]
                            .into_iter()
                            .filter_map(nonblank);
                            let name = spellings.next();
                            if spellings.any(|spelling| Some(&spelling) != name.as_ref()) {
                                return None;
                            }
                            match nonblank(t.get("type")).as_deref() {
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
                .unwrap_or_default()
        });
    // Whether an offered declaration is named by the subset, kind
    // included. Every name spelling present must agree, mirroring
    // the Chat/free lanes: a declaration whose spellings differ is
    // ambiguous about which tool it declares.
    fn entry_keeps(allowed: &std::collections::HashSet<AllowedTool>, t: &Value) -> bool {
        let ty = t
            .get("type")
            .and_then(Value::as_str)
            .filter(|ty| !ty.trim().is_empty());
        // Kind is the `type` discriminator alone: a server-typed
        // tool carrying a `function` container is still a server
        // tool, and a function/name-only entry must not keep it.
        // The offered name may sit in any spelling (canonical
        // custom tools nest it under `custom.name`); agreement is
        // checked below.
        let is_server = matches!(ty, Some(ty) if ty != "function" && ty != "custom");
        let offered_name = [
            t.get("name"),
            t.pointer("/function/name"),
            t.pointer("/custom/name"),
        ]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find(|name| !name.trim().is_empty());
        let spellings_agree = [
            t.get("name"),
            t.pointer("/function/name"),
            t.pointer("/custom/name"),
        ]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .all(|name| Some(name) == offered_name);
        if !spellings_agree {
            return false;
        }
        // The entries that could keep this tool, by kind: a server
        // tool is kept by a type-only entry or one naming it; a
        // function/custom tool by its kind entry or a name-only
        // entry.
        if is_server {
            let ty = ty.unwrap_or_default().to_string();
            allowed.contains(&AllowedTool::Server {
                ty: ty.clone(),
                name: None,
            }) || offered_name.is_some_and(|name| {
                allowed.contains(&AllowedTool::Server {
                    ty,
                    name: Some(name.to_string()),
                })
            })
        } else {
            offered_name.is_some_and(|name| {
                allowed.contains(&AllowedTool::Named(name.to_string()))
                    || allowed.contains(&if ty == Some("custom") {
                        AllowedTool::Custom(name.to_string())
                    } else {
                        AllowedTool::Function(name.to_string())
                    })
            })
        }
    }
    // Prune declarations nested inside a kept declaration to the
    // same subset, mirroring the Chat/free lanes. A kept server
    // tool forwards verbatim (below), so without this an excluded
    // tool declared in its nested `tools[]` rode along callable.
    // A non-array nested `tools` cannot be pruned entry-wise and
    // goes entirely; an array left empty goes too. Cross-kind
    // containers go per type: a function tool carrying a `custom`
    // container also declares a custom tool the subset never
    // allowed, and vice versa; a server tool declares neither.
    fn prune_nested_tools(tool: &mut Value, allowed: &std::collections::HashSet<AllowedTool>) {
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
                children.retain(|child| entry_keeps(allowed, child));
                for child in children.iter_mut() {
                    prune_nested_tools(child, allowed);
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
                prune_nested_tools(nested, allowed);
            }
        }
    }
    if let Some(tools) = body.get("tools").and_then(|t| t.as_array()) {
        let cl_tools: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                if let Some(allowed) = &allowed_tools {
                    if !entry_keeps(allowed, t) {
                        return None;
                    }
                }
                // Typed server/built-in tools (web_search, ...) forward
                // verbatim; mangling one into a schema-less custom tool
                // is an upstream 400 and loses the capability. Under a
                // subset, declarations nested inside the verbatim copy
                // still prune to that subset.
                if let Some(ty) = t.get("type").and_then(Value::as_str) {
                    if ty != "function" && ty != "custom" {
                        // Server tool, function/custom container
                        // or not: forward verbatim minus the
                        // containers, which would reclassify it
                        // downstream. Under a subset, declarations
                        // nested inside the verbatim copy still
                        // prune to that subset.
                        let mut server = t.clone();
                        if let Some(object) = server.as_object_mut() {
                            object.remove("function");
                            object.remove("custom");
                        }
                        if let Some(allowed) = &allowed_tools {
                            prune_nested_tools(&mut server, allowed);
                        }
                        return Some(server);
                    }
                }
                let f = t.get("function").unwrap_or(t);
                // Canonical custom tools nest the name under
                // `custom.name`.
                let name = f
                    .get("name")
                    .or_else(|| t.pointer("/custom/name"))?
                    .as_str()?;
                let mut c = json!({"name": name});
                if let Some(d) = f.get("description") {
                    c["description"] = d.clone();
                }
                if let Some(p) = f.get("parameters").or_else(|| f.get("input_schema")) {
                    c["input_schema"] = crate::translate::helpers::coerce_tool_schema(p);
                }
                if let Some(strict) = f.get("strict").or_else(|| t.get("strict")) {
                    c["strict"] = strict.clone();
                }
                if let Some(cc) = t.get("cache_control").or_else(|| f.get("cache_control")) {
                    c["cache_control"] = cc.clone();
                }
                Some(c)
            })
            .collect();
        if !cl_tools.is_empty() {
            out["tools"] = Value::Array(cl_tools);
        }
    }
    if let Some(tc) = body.get("tool_choice") {
        match tc {
            Value::String(s) => match s.as_str() {
                "required" => out["tool_choice"] = json!({"type": "any"}),
                // Dropping "none" made the upstream default to auto: the
                // client explicitly forbade tools and the model was handed
                // the whole toolset anyway.
                "none" => out["tool_choice"] = json!({"type": "none"}),
                _ => out["tool_choice"] = json!({"type": "auto"}),
            },
            Value::Object(_) => {
                // Every spelling clients emit: nested
                // {type:function,function:{name}}, flat Responses
                // {type:function,name}, Anthropic {type:tool,name},
                // {type:auto|any|none}, {type:allowed_tools,tools:[...]}.
                // Reading only /function/name produced name:"" for the
                // flat forms — a guaranteed upstream rejection.
                let ty = tc.get("type").and_then(Value::as_str).unwrap_or("");
                let name = tc
                    .pointer("/function/name")
                    .or_else(|| tc.get("name"))
                    .and_then(Value::as_str)
                    .filter(|n| !n.is_empty());
                out["tool_choice"] = match (ty, name) {
                    ("auto", _) => json!({"type": "auto"}),
                    ("any" | "required", _) => json!({"type": "any"}),
                    ("none", _) => json!({"type": "none"}),
                    // The offered tools were pruned to the subset
                    // above, so `any` now means "one of the subset"
                    // and `auto` keeps the may-answer half of
                    // mode:auto. An empty/unnameable subset fails
                    // closed as `none` (validation 400s it first on
                    // the gateway path).
                    ("allowed_tools", _) => {
                        if allowed_tools.as_ref().is_some_and(|tools| tools.is_empty()) {
                            json!({"type": "none"})
                        } else if tc.get("mode").and_then(Value::as_str) == Some("required") {
                            json!({"type": "any"})
                        } else {
                            json!({"type": "auto"})
                        }
                    }
                    (_, Some(name)) => json!({"type": "tool", "name": name}),
                    _ => json!({"type": "auto"}),
                };
            }
            _ => {}
        }
    }
    if body.get("parallel_tool_calls").and_then(Value::as_bool) == Some(false) {
        // Anthropic spells this on tool_choice; without it a client that
        // forbade parallel calls still got batched tool_use blocks.
        let mut tc = out
            .get("tool_choice")
            .cloned()
            .unwrap_or_else(|| json!({"type": "auto"}));
        tc["disable_parallel_tool_use"] = json!(true);
        out["tool_choice"] = tc;
    }
    // Structured output + output_config: map response_format onto
    // Anthropic's output_config.format; an explicit output_config in
    // the body wins verbatim. Dropping both turned a schema-bound
    // request into free-form prose with a 200.
    if let Some(oc) = body.get("output_config") {
        if oc.is_object() {
            out["output_config"] = oc.clone();
        }
    } else if let Some(format) = body.get("response_format") {
        match format.get("type").and_then(Value::as_str) {
            Some("json_schema") => {
                let schema = format
                    .pointer("/json_schema/schema")
                    .cloned()
                    .unwrap_or(json!({"type": "object"}));
                out["output_config"] = json!({
                    "format": {"type": "json_schema", "schema": schema}
                });
            }
            Some("json_object") => {
                out["output_config"] = json!({
                    "format": {"type": "json_schema", "schema": {"type": "object"}}
                });
            }
            _ => {}
        }
    }
    if let Some(v) = body.get("service_tier") {
        if !v.is_null() {
            out["service_tier"] = v.clone();
        }
    }
    out
}

// ---------- responses: claude (JSON) → openai (JSON) ----------

pub fn claude_response_to_openai(cl: &Value, model: &str) -> Value {
    let mut annotations: Vec<Value> = Vec::new();
    let mut text_parts: Vec<String> = Vec::new();
    let mut reasoning_parts: Vec<String> = Vec::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    let mut media_parts: Vec<Value> = Vec::new();
    if let Some(blocks) = cl.get("content").and_then(|c| c.as_array()) {
        for b in blocks {
            match b.get("type").and_then(|t| t.as_str()) {
                Some("text") => {
                    let text = b.get("text").and_then(|t| t.as_str()).unwrap_or("");
                    if let Some(citations) = b.get("citations").and_then(Value::as_array) {
                        let start: usize =
                            text_parts.iter().map(|p| p.chars().count()).sum();
                        let end = start + text.chars().count();
                        for citation in citations {
                            let mut citation = citation.clone();
                            if let Some(obj) = citation.as_object_mut() {
                                obj.entry("start_index".to_string())
                                    .or_insert_with(|| json!(start));
                                obj.entry("end_index".to_string())
                                    .or_insert_with(|| json!(end));
                            }
                            annotations.extend(
                                crate::translate::responses::normalize_annotations(
                                    &Value::Array(vec![citation]),
                                ),
                            );
                        }
                    }
                    text_parts.push(text.to_string());
                }
                Some("thinking") => reasoning_parts.push(
                    b.get("thinking")
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_string(),
                ),
                Some("tool_use") => {
                    tool_calls.push(json!({
                        "id": b.get("id").cloned().filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                            .unwrap_or_else(|| json!(format!("call_{}", uuid::Uuid::new_v4().simple()))),
                        "type": "function",
                        "function": {
                            "name": b.get("name").cloned().unwrap_or(json!("")),
                            "arguments": b.get("input").cloned().unwrap_or(json!({})).to_string(),
                        }
                    }));
                }
                Some("image") => media_parts.push(json!({
                    "type": "image_url",
                    "image_url": claude_image_source_to_url(&b["source"]),
                })),
                Some("document") => media_parts.push(claude_document_to_openai_part(b)),
                _ => {}
            }
        }
    }
    // Some Anthropic-compatible providers return plain-string content.
    if text_parts.is_empty() {
        if let Some(s) = cl.get("content").and_then(Value::as_str) {
            text_parts.push(s.to_string());
        }
    }
    let has_tool_calls = !tool_calls.is_empty();
    let mut message = json!({"role": "assistant"});
    if !media_parts.is_empty() {
        let mut parts: Vec<Value> = Vec::new();
        if !text_parts.is_empty() {
            parts.push(json!({"type": "text", "text": text_parts.join("")}));
        }
        parts.extend(media_parts);
        message["content"] = Value::Array(parts);
    } else if !text_parts.is_empty() {
        message["content"] = Value::String(text_parts.join(""));
    } else if has_tool_calls {
        // OpenAI's shape for a pure tool-call turn is content: null; a
        // missing key breaks strict client deserializers.
        message["content"] = Value::Null;
    }
    if has_tool_calls {
        message["tool_calls"] = Value::Array(tool_calls);
    }
    if !annotations.is_empty() {
        message["annotations"] = Value::Array(annotations);
    }
    if !reasoning_parts.is_empty() {
        message["reasoning_content"] = json!(reasoning_parts.join(""));
    }
    let stop = cl
        .get("stop_reason")
        .and_then(|s| s.as_str())
        .unwrap_or("end_turn");
    if stop == "refusal" {
        // OpenAI clients key on message.refusal; content_filter alone
        // with empty content reads as a broken empty completion.
        let refusal = if text_parts.is_empty() {
            "The model refused to respond.".to_string()
        } else {
            text_parts.join("")
        };
        message["refusal"] = Value::String(refusal);
        if message.get("content").is_none() {
            message["content"] = Value::Null;
        }
    }
    let finish = if has_tool_calls && stop == "end_turn" {
        "tool_calls"
    } else {
        claude_stop_to_finish_reason(stop)
    };
    let usage = cl.get("usage").cloned().unwrap_or(json!({}));
    // Anthropic input_tokens excludes cache creation/read tokens, OpenAI
    // prompt_tokens includes everything the prompt cost. Reporting only
    // input_tokens undercounts cached prompts (often to near zero).
    let input = usage
        .get("input_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let cache_read = usage
        .get("cache_read_input_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let cache_write = usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let output = usage
        .get("output_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let prompt_tokens = input
        .saturating_add(cache_read)
        .saturating_add(cache_write);
    let mut openai_usage = json!({
        "prompt_tokens": prompt_tokens,
        "completion_tokens": output,
        "total_tokens": prompt_tokens.saturating_add(output),
    });
    if cache_read > 0 || cache_write > 0 {
        openai_usage["prompt_tokens_details"] = json!({
            "cached_tokens": cache_read,
            "cache_creation_tokens": cache_write,
        });
    }
    let id = cl
        .get("id")
        .and_then(|i| i.as_str())
        .unwrap_or("msg_omniroute");
    let cid = if id.starts_with("chatcmpl-") {
        id.to_string()
    } else {
        format!("chatcmpl-{}", id.trim_start_matches("msg_"))
    };
    json!({
        "id": cid,
        "object": "chat.completion",
        // Claude responses carry no created stamp; 0 claimed 1970.
        // The translation instant is the honest upper bound.
        "created": cl.get("created").cloned().unwrap_or_else(|| json!(crate::translate::responses::now_unix())),
        "model": model,
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": openai_usage
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_request_with_system_and_tools_translates() {
        let cl = json!({
            "model": "claude-3",
            "max_tokens": 100,
            "system": "You are helpful.",
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "hello"}]},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "tu1", "name": "get", "input": {"a": 1}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu1", "content": "42"}]}
            ],
            "tools": [{"name": "get", "description": "Get it", "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "tool", "name": "get"},
            "stop_sequences": ["STOP"]
        });
        let oai = claude_request_to_openai(&cl);
        assert_eq!(oai["model"], "claude-3");
        assert_eq!(oai["max_tokens"], 100);
        assert_eq!(oai["stop"], json!(["STOP"]));
        assert_eq!(oai["stop"], json!(["STOP"]));
        let msgs = oai["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[0]["content"], "You are helpful.");
        assert_eq!(msgs[1]["role"], "user");
        assert_eq!(msgs[2]["role"], "assistant");
        assert_eq!(msgs[2]["tool_calls"][0]["function"]["name"], "get");
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["tool_call_id"], "tu1");
        assert_eq!(oai["tools"][0]["function"]["name"], "get");
        assert_eq!(oai["tools"][0]["function"]["parameters"]["type"], "object");
        assert_eq!(oai["tool_choice"]["function"]["name"], "get");
    }

    #[test]
    fn openai_request_to_claude_system_and_tools() {
        let oai = json!({
            "model": "gpt-4o",
            "max_tokens": 55,
            "messages": [
                {"role": "system", "content": "Be terse."},
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "call_1", "type": "function", "function": {"name": "add", "arguments": "{\"x\":1}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "2"}
            ],
            "tools": [{"type": "function", "function": {"name": "add", "parameters": {"type": "object"}}}],
            "tool_choice": "required",
            "stop": ["END", "STOP"]
        });
        let cl = openai_request_to_claude(&oai);
        assert_eq!(cl["system"], "Be terse.");
        assert_eq!(cl["max_tokens"], 55);
        assert_eq!(cl["stop_sequences"], json!(["END", "STOP"]));
        let msgs = cl["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[1]["content"][0]["type"], "tool_use");
        assert_eq!(msgs[1]["content"][0]["input"]["x"], 1);
        assert_eq!(msgs[2]["role"], "user");
        assert_eq!(msgs[2]["content"][0]["tool_use_id"], "call_1");
        assert_eq!(cl["tools"][0]["name"], "add");
        assert_eq!(cl["tool_choice"]["type"], "any");
    }

    #[test]
    fn replay_keeps_one_sanitised_id_for_the_call_and_its_result() {
        let oai = json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "call.abc:123", "type": "function", "function": {"name": "add", "arguments": "{}"}}
                ]},
                {"role": "tool", "tool_call_id": "call.abc:123", "content": "2"}
            ]
        });
        let cl = openai_request_to_claude(&oai);
        let msgs = cl["messages"].as_array().unwrap();
        let use_id = msgs[1]["content"][0]["id"].as_str().unwrap();
        let result_id = msgs[2]["content"][0]["tool_use_id"].as_str().unwrap();
        assert_eq!(use_id, "call_abc_123");
        assert_eq!(
            result_id, use_id,
            "a tool_result must name the same id as its tool_use, or Anthropic 400s"
        );
    }

    #[test]
    fn response_tool_use_ids_are_anthropic_safe_even_when_absent() {
        let oai = json!({
            "id": "chatcmpl-1",
            "choices": [{"index": 0, "finish_reason": "tool_calls", "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [
                    {"id": "call.abc:123", "type": "function", "function": {"name": "add", "arguments": "{}"}},
                    {"type": "function", "function": {"name": "sub", "arguments": "{}"}}
                ]
            }}]
        });
        let cl = openai_response_to_claude(&oai, "claude-3");
        let blocks = cl["content"].as_array().unwrap();
        assert_eq!(blocks[0]["id"], "call_abc_123");
        let minted = blocks[1]["id"].as_str().unwrap();
        assert!(
            minted.starts_with("tool_")
                && minted
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "an id-less call still gets an Anthropic-safe id, got {minted}"
        );
    }

    #[test]
    fn openai_reasoning_fields_map_to_claude_thinking() {
        let cl = openai_request_to_claude(&json!({
            "model": "claude-sonnet-4-5",
            "max_completion_tokens": 4096,
            "reasoning_effort": "high",
            "messages": [{"role": "user", "content": "hi"}]
        }));
        assert_eq!(cl["max_tokens"], 4096);
        assert_eq!(cl["thinking"]["type"], "enabled");
    }

    #[test]
    fn openai_json_to_claude_json() {
        let oai = json!({
            "id": "chatcmpl-123",
            "model": "gpt-4o",
            "choices": [{"index": 0, "finish_reason": "tool_calls", "message": {
                "role": "assistant", "content": "thinking...",
                "tool_calls": [{"id": "call_9", "type": "function", "function": {"name": "f", "arguments": "{\"k\":2}"}}]
            }}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5}
        });
        let cl = openai_response_to_claude(&oai, "gpt-4o");
        assert_eq!(cl["id"], "msg_123");
        assert_eq!(cl["type"], "message");
        assert_eq!(cl["role"], "assistant");
        assert_eq!(cl["content"][0]["type"], "text");
        assert_eq!(cl["content"][1]["type"], "tool_use");
        assert_eq!(cl["content"][1]["input"]["k"], 2);
        assert_eq!(cl["stop_reason"], "tool_use");
        assert_eq!(cl["usage"]["input_tokens"], 10);
        assert_eq!(cl["usage"]["output_tokens"], 5);
    }

    #[test]
    fn claude_json_to_openai_json() {
        let cl = json!({
            "id": "msg_01",
            "type": "message",
            "role": "assistant",
            "model": "claude-3",
            "content": [
                {"type": "text", "text": "hello "},
                {"type": "text", "text": "world"},
                {"type": "tool_use", "id": "tu", "name": "f", "input": {"q": true}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 7, "output_tokens": 3}
        });
        let oai = claude_response_to_openai(&cl, "claude-3");
        assert_eq!(oai["id"], "chatcmpl-01");
        assert_eq!(oai["object"], "chat.completion");
        let choice = &oai["choices"][0];
        assert_eq!(choice["message"]["content"], "hello world");
        assert_eq!(choice["message"]["tool_calls"][0]["function"]["name"], "f");
        assert_eq!(choice["finish_reason"], "tool_calls");
        assert_eq!(oai["usage"]["prompt_tokens"], 7);
        assert_eq!(oai["usage"]["completion_tokens"], 3);
        assert_eq!(oai["usage"]["total_tokens"], 10);
    }

    #[test]
    fn image_url_to_claude_data_url() {
        let oai = json!({
            "model": "claude-3", "max_tokens": 100,
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "what is this?"},
                {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,aGVsbG8="}}
            ]}]
        });
        let cl = openai_request_to_claude(&oai);
        let block = &cl["messages"][0]["content"][1];
        assert_eq!(block["type"], "image");
        assert_eq!(block["source"]["type"], "base64");
        assert_eq!(block["source"]["media_type"], "image/jpeg");
        assert_eq!(block["source"]["data"], "aGVsbG8=");
    }

    #[test]
    fn claude_image_block_to_openai() {
        let cl = json!({
            "model": "c", "max_tokens": 10,
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "describe"},
                {"type": "image", "source": {"type": "url", "url": "https://x.test/img.png"}},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}}
            ]}]
        });
        let oai = claude_request_to_openai(&cl);
        let parts = &oai["messages"][0]["content"];
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(parts[1]["image_url"]["url"], "https://x.test/img.png");
        assert_eq!(parts[2]["image_url"]["url"], "data:image/png;base64,QUJD");
    }

    #[test]
    fn pdf_parts_map_between_openai_and_claude() {
        let oai = json!({
            "model": "claude-sonnet-4-5",
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "summarize"},
                {"type": "file", "file": {"filename": "a.pdf", "file_data": "data:application/pdf;base64,JVBERi0="}}
            ]}]
        });
        let cl = openai_request_to_claude(&oai);
        assert_eq!(cl["messages"][0]["content"][1]["type"], "document");
        assert_eq!(
            cl["messages"][0]["content"][1]["source"]["media_type"],
            "application/pdf"
        );

        let back = claude_request_to_openai(&json!({
            "model": "claude-sonnet-4-5",
            "messages": [{"role": "user", "content": [{
                "type": "document",
                "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERi0="}
            }]}]
        }));
        assert_eq!(back["messages"][0]["content"][0]["type"], "file");
        assert_eq!(
            back["messages"][0]["content"][0]["file"]["filename"],
            "document.pdf"
        );
    }

    #[test]
    fn stop_reason_roundtrip() {
        for (finish, stop) in [
            ("stop", "end_turn"),
            ("length", "max_tokens"),
            ("tool_calls", "tool_use"),
        ] {
            assert_eq!(finish_reason_to_claude_stop(finish), stop);
            assert_eq!(claude_stop_to_finish_reason(stop), finish);
        }
    }
}

#[cfg(test)]
mod thinking_budget_tests {
    use super::openai_request_to_claude;
    use serde_json::json;

    /// X4: Anthropic refuses a body whose `thinking.budget_tokens` is
    /// greater than or equal to `max_tokens`, so clamp strictly below.
    #[test]
    fn the_thinking_budget_never_exceeds_max_tokens() {
        let body = json!({
            "model": "m", "max_tokens": 4096,
            "reasoning": {"enabled": true, "max_tokens": 8192},
            "messages": []
        });
        let out = openai_request_to_claude(&body);
        assert_eq!(out["max_tokens"], 4096);
        assert_eq!(
            out["thinking"]["budget_tokens"], 4095,
            "a budget at or above the cap would be rejected: {out}"
        );
    }

    #[test]
    fn an_effort_budget_is_clamped_too() {
        let body = json!({
            "model": "m", "max_tokens": 4096,
            "reasoning_effort": "medium",
            "messages": []
        });
        let out = openai_request_to_claude(&body);
        let budget = out["thinking"]["budget_tokens"].as_i64().unwrap();
        assert!(
            budget <= 4096,
            "effort medium produced a budget of {budget}, above the 4096 cap"
        );
    }

    #[test]
    fn a_smaller_budget_is_left_alone() {
        let body = json!({
            "model": "m", "max_tokens": 8192,
            "reasoning": {"enabled": true, "max_tokens": 1024},
            "messages": []
        });
        let out = openai_request_to_claude(&body);
        assert_eq!(out["thinking"]["budget_tokens"], 1024);
    }
}

#[cfg(test)]
mod claude_lane_fidelity_tests {
    use super::openai_request_to_claude;
    use serde_json::{json, Value};

    /// N4: a tool that is not in the nested `function` form used to be
    /// dropped by `t.get("function")?`, so the model was offered one tool
    /// fewer than the client declared — on this lane only.
    #[test]
    fn a_custom_tool_is_not_dropped() {
        let body = json!({
            "messages": [],
            "tools": [
                {"type": "function", "function": {"name": "top_level"}},
                {"type": "custom", "name": "run_sql", "description": "run a query"}
            ]
        });
        let out = openai_request_to_claude(&body);
        let names: Vec<&str> = out["tools"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.get("name").and_then(|n| n.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        println!("claude tools: {names:?}");
        assert!(names.contains(&"top_level"));
        assert!(
            names.contains(&"run_sql"),
            "the custom tool was dropped: {names:?}"
        );
    }

    /// N5a: `tool_choice: "none"` must reach the upstream as "none" — dropping
    /// it made the upstream default to auto and the model got the toolset.
    #[test]
    fn tool_choice_none_survives() {
        let out = openai_request_to_claude(&json!({"messages": [], "tool_choice": "none"}));
        assert_eq!(out["tool_choice"]["type"], "none");
    }

    #[test]
    fn tool_choice_required_becomes_any() {
        let out = openai_request_to_claude(&json!({"messages": [], "tool_choice": "required"}));
        assert_eq!(out["tool_choice"]["type"], "any");
    }

    /// allowed_tools subset x mode matrix: the excluded tool must be
    /// absent from the offered tools (Anthropic `any` ranges over the
    /// whole tools array), mode:auto must not force a call, and a
    /// nameless subset fails closed instead of widening.
    #[test]
    fn allowed_tools_prunes_to_subset_and_honours_mode() {
        let offered = json!([
            {"type": "function", "function": {"name": "read"}},
            {"type": "function", "function": {"name": "search"}},
            {"type": "function", "function": {"name": "delete"}},
            {"type": "web_search_20250305", "name": "web_search"}
        ]);
        for (subset, mode, want_tools, want_choice) in [
            (json!([{"type": "function", "name": "read"}]), "auto",
             vec!["read"], "auto"),
            (json!([{"type": "function", "name": "read"}]), "required",
             vec!["read"], "any"),
            (json!([{"type": "function", "name": "read"},
                    {"type": "function", "function": {"name": "search"}}]), "auto",
             vec!["read", "search"], "auto"),
            (json!([{"type": "function", "name": "read"},
                    {"type": "function", "name": "search"}]), "required",
             vec!["read", "search"], "any"),
            // Server tool kept when named by type (and pruned in
            // every case above, where it is not named).
            (json!([{"type": "function", "name": "read"},
                    {"type": "web_search_20250305"}]), "required",
             vec!["read", "web_search"], "any"),
            (json!([{"type": "function"}]), "auto", vec![], "none"),
            (json!([{"type": "function"}]), "required", vec![], "none"),
            (json!([]), "required", vec![], "none"),
        ] {
            let out = openai_request_to_claude(&json!({
                "messages": [], "tools": offered,
                "tool_choice": {"type": "allowed_tools", "mode": mode, "tools": subset}
            }));
            let names: Vec<&str> = out["tools"].as_array()
                .map(|a| a.iter().filter_map(|t| t["name"].as_str()).collect())
                .unwrap_or_default();
            assert_eq!(names, want_tools, "subset {subset} mode {mode}");
            assert!(!names.contains(&"delete"), "excluded tool offered: {out}");
            assert_eq!(out["tool_choice"]["type"], want_choice,
                       "subset {subset} mode {mode}");
        }
    }

    /// Kind collisions must not widen: a subset entry naming one kind
    /// never keeps a same-named tool of another kind, and a blank flat
    /// name never shadows a nested name or a server type.
    #[test]
    fn allowed_tools_kind_collision_does_not_widen() {
        let server = json!({"type": "web_search_20250305", "name": "web_search"});
        let function = json!({"type": "function", "function": {"name": "web_search"}});
        let custom = json!({"type": "custom", "name": "read"});
        let read_fn = json!({"type": "function", "function": {"name": "read"}});
        for (offered, subset, want) in [
            // Function subset, only the server tool offered.
            (vec![server.clone()],
             json!([{"type": "function", "name": "web_search"}]), vec![]),
            // Server subset, only the function offered.
            (vec![function.clone()],
             json!([{"type": "web_search_20250305", "name": "web_search"}]), vec![]),
            // Server subset with a mismatched name keeps nothing.
            (vec![server.clone()],
             json!([{"type": "web_search_20250305", "name": "other"}]), vec![]),
            // Server subset, exact type+name keeps it.
            (vec![server.clone()],
             json!([{"type": "web_search_20250305", "name": "web_search"}]),
             vec!["web_search"]),
            // Function subset must not keep a same-named custom tool,
            // and a custom subset must not keep the function.
            (vec![custom.clone()],
             json!([{"type": "function", "name": "read"}]), vec![]),
            (vec![read_fn.clone()],
             json!([{"type": "custom", "name": "read"}]), vec![]),
            (vec![custom.clone()],
             json!([{"type": "custom", "name": "read"}]), vec!["read"]),
            // Name-only entry matches function/custom by name, never
            // a server tool.
            (vec![custom.clone()], json!([{"name": "read"}]), vec!["read"]),
            (vec![server.clone()], json!([{"name": "web_search"}]), vec![]),
            // Server-typed hybrid with a function container is
            // still a server tool.
            (
                vec![json!({"type": "web_search_20250305", "name": "web_search",
                         "function": {"name": "web_search"}})],
                json!([{"type": "function", "name": "web_search"}]),
                vec![],
            ),
            // Nested-named server entry names one server tool only.
            (
                vec![
                    json!({"type": "web_search_20250305", "name": "search_a"}),
                    json!({"type": "web_search_20250305", "name": "search_b"}),
                ],
                json!([{"type": "web_search_20250305",
                     "function": {"name": "search_a"}}]),
                vec!["search_a"],
            ),
            // Canonical custom tool nests its name under custom.name.
            (
                vec![json!({"type": "custom", "name": "read",
                         "custom": {"name": "read"}})],
                json!([{"type": "custom", "custom": {"name": "read"}}]),
                vec!["read"],
            ),
            // Blank flat name falls through to nested name / server type.
            (vec![read_fn.clone(), server.clone()],
             json!([{"name": " ", "function": {"name": "read"}}]), vec!["read"]),
            (vec![read_fn, server],
             json!([{"name": " ", "type": "web_search_20250305"}]),
             vec!["web_search"]),
        ] {
            let out = openai_request_to_claude(&json!({
                "messages": [], "tools": offered,
                "tool_choice": {"type": "allowed_tools", "mode": "required",
                                "tools": subset}
            }));
            let names: Vec<&str> = out["tools"].as_array()
                .map(|a| a.iter().filter_map(|t| t["name"].as_str()).collect())
                .unwrap_or_default();
            assert_eq!(names, want, "subset {subset}");
            assert_eq!(out["tool_choice"]["type"], "any", "subset {subset}");
        }
    }

    /// Subset-entry name spellings: a server entry named only via
    /// `function.name` names that one server tool, not every tool
    /// of its type; an entry whose spellings disagree names
    /// nothing instead of resolving flat-first.
    #[test]
    fn allowed_tools_subset_entry_name_spellings() {
        let offered = json!([
            {"type": "web_search", "name": "search"},
            {"type": "web_search", "name": "other"},
            {"type": "function", "function": {"name": "read"}},
            {"type": "function", "function": {"name": "delete"}}
        ]);
        let names = |out: &Value| -> Vec<String> {
            out["tools"].as_array()
                .map(|a| a.iter()
                    .filter_map(|t| t["name"].as_str().map(str::to_string))
                    .collect())
                .unwrap_or_default()
        };
        let out = openai_request_to_claude(&json!({
            "messages": [], "tools": offered,
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                "tools": [{"type": "web_search",
                           "function": {"name": "other"}}]}
        }));
        assert_eq!(names(&out), vec!["other".to_string()], "{out}");
        assert_eq!(out["tool_choice"]["type"], "any", "{out}");

        for subset_entry in [
            json!({"type": "function", "name": "read",
                   "function": {"name": "delete"}}),
            json!({"type": "web_search", "name": "search",
                   "function": {"name": "other"}}),
            json!({"name": "read", "custom": {"name": "delete"}}),
        ] {
            let out = openai_request_to_claude(&json!({
                "messages": [], "tools": offered,
                "tool_choice": {"type": "allowed_tools", "mode": "required",
                                "tools": [subset_entry]}
            }));
            assert_eq!(names(&out), Vec::<String>::new(), "{out}");
            assert_eq!(out["tool_choice"]["type"], "none", "{out}");
        }
    }

    /// A kept server tool forwards verbatim, but declarations
    /// nested inside it prune to the subset like the other lanes:
    /// an excluded tool in its nested `tools[]` must not ride
    /// along callable. Without a subset the tool is the client
    /// surface and stays untouched.
    #[test]
    fn allowed_tools_prunes_nested_declarations_in_kept_server_tool() {
        let offered = json!([
            {"type": "web_search", "name": "web_search",
             "tools": [
                 {"type": "function", "function": {"name": "read",
                     "tools": [{"type": "function",
                                "function": {"name": "delete"}}]}},
                 {"type": "function", "function": {"name": "delete"}},
                 // Kind collision: a nested custom `read` is not
                 // the allowed function `read`.
                 {"type": "custom", "name": "read"}
             ],
             "custom": {"tools": [
                 {"type": "function", "function": {"name": "delete"}}]}},
            {"type": "function", "function": {"name": "read"}},
            {"type": "function", "function": {"name": "delete"}}
        ]);
        let out = openai_request_to_claude(&json!({
            "messages": [], "tools": offered,
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                "tools": [{"type": "web_search", "name": "web_search"},
                          {"type": "function", "name": "read"}]}
        }));
        assert!(!out.to_string().contains("delete"), "{out}");
        let server = &out["tools"][0];
        assert_eq!(server["name"], "web_search", "{out}");
        assert_eq!(server["tools"].as_array().unwrap().len(), 1, "{out}");
        assert_eq!(server["tools"][0]["function"]["name"], "read", "{out}");
        assert!(server["tools"][0]["function"].get("tools").is_none(), "{out}");
        // Cross-kind containers go per type: a server tool
        // declares neither a function nor a custom tool.
        assert!(server.get("function").is_none(), "{out}");
        assert!(server.get("custom").is_none(), "{out}");

        // A nested `tools` value that is not an array cannot be
        // pruned entry-wise and goes entirely.
        let out = openai_request_to_claude(&json!({
            "messages": [],
            "tools": [{"type": "web_search", "name": "web_search",
                       "tools": "delete"}],
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                "tools": [{"type": "web_search", "name": "web_search"}]}
        }));
        assert!(!out.to_string().contains("delete"), "{out}");
        assert!(out["tools"][0].get("tools").is_none(), "{out}");

        // No subset: verbatim, nested declarations included.
        let out = openai_request_to_claude(&json!({
            "messages": [], "tools": offered
        }));
        assert_eq!(out["tools"][0]["tools"].as_array().unwrap().len(), 3, "{out}");
    }

    #[test]
    fn allowed_tools_survives_claude_to_openai() {
        let tc = json!({"type": "allowed_tools", "mode": "required",
                        "tools": [{"type": "function", "name": "read"}]});
        let out = super::claude_request_to_openai(&json!({
            "messages": [], "tool_choice": tc
        }));
        assert_eq!(out["tool_choice"], tc);
    }
}

#[cfg(test)]
mod api_compat_edge_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn openai_temperature_is_clamped_to_the_anthropic_range() {
        let cl = openai_request_to_claude(&json!({
            "messages": [{"role": "user", "content": "hi"}],
            "temperature": 1.5, "top_p": 1.2, "top_k": 40,
            "user": "u-1", "metadata": {"trace": "abc"}
        }));
        assert_eq!(cl["temperature"], 1.0);
        assert_eq!(cl["top_p"], 1.0);
        assert_eq!(cl["top_k"], 40);
        // No top-level `user`, and metadata carries only user_id.
        assert!(cl.get("user").is_none());
        assert_eq!(cl["metadata"], json!({"user_id": "u-1"}));
    }

    #[test]
    fn reasoning_effort_none_disables_thinking_instead_of_enabling_it() {
        let cl = openai_request_to_claude(&json!({
            "messages": [], "reasoning_effort": "none"
        }));
        assert_eq!(cl["thinking"], json!({"type": "disabled"}));
        let cl = openai_request_to_claude(&json!({
            "messages": [], "reasoning": {"enabled": false}
        }));
        assert_eq!(cl["thinking"], json!({"type": "disabled"}));
    }

    #[test]
    fn adaptive_thinking_and_disable_parallel_survive_claude_to_openai() {
        let oai = claude_request_to_openai(&json!({
            "model": "claude", "max_tokens": 100,
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "high"},
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"name": "f", "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "auto", "disable_parallel_tool_use": true}
        }));
        assert_eq!(oai["reasoning"]["enabled"], true);
        assert_eq!(oai["reasoning_effort"], "high");
        assert_eq!(oai["parallel_tool_calls"], false);
    }

    #[test]
    fn parallel_tool_calls_false_maps_to_disable_parallel_tool_use() {
        let cl = openai_request_to_claude(&json!({
            "messages": [], "parallel_tool_calls": false,
            "tools": [{"type": "function", "function": {"name": "f"}}]
        }));
        assert_eq!(cl["tool_choice"]["disable_parallel_tool_use"], true);
    }

    #[test]
    fn claude_native_blocks_survive_openai_to_claude() {
        let cl = openai_request_to_claude(&json!({
            "messages": [
                {"role": "user", "content": [
                    {"type": "container_upload", "file_id": "f1"},
                    {"type": "text", "text": "hi"}]},
                {"role": "assistant", "content": [
                    {"type": "server_tool_use", "id": "s1", "name": "web_fetch",
                     "input": {"url": "https://example.com"}},
                    {"type": "web_fetch_tool_result", "tool_use_id": "s1",
                     "content": {"type": "web_fetch_result", "url": "https://example.com"}},
                    {"type": "mcp_tool_use", "id": "m1", "name": "lookup", "input": {}}]},
                {"role": "user", "content": [
                    {"type": "mcp_tool_result", "tool_use_id": "m1", "content": "ok"}]}
            ]
        }));
        let types: Vec<&str> = cl["messages"].as_array().unwrap().iter()
            .flat_map(|m| m["content"].as_array().unwrap().iter()
                .filter_map(|b| b["type"].as_str()).collect::<Vec<_>>())
            .collect();
        assert_eq!(types, [
            "container_upload", "text", "server_tool_use",
            "web_fetch_tool_result", "mcp_tool_use", "mcp_tool_result",
        ]);
    }

    #[test]
    fn tool_result_error_and_image_survive_claude_to_openai() {
        let oai = claude_request_to_openai(&json!({
            "model": "claude", "max_tokens": 10,
            "messages": [{"role": "user", "content": [{
                "type": "tool_result", "tool_use_id": "t1", "is_error": true,
                "content": [
                    {"type": "text", "text": "boom"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}}
                ]
            }]}]
        }));
        let content = &oai["messages"][0]["content"];
        assert_eq!(content[0]["text"], "[tool error] boom");
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(content[1]["image_url"]["url"], "data:image/png;base64,QUJD");
    }

    #[test]
    fn tool_result_image_url_becomes_a_claude_image_block() {
        let cl = openai_request_to_claude(&json!({
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "tool", "tool_call_id": "c1", "content": [
                    {"type": "text", "text": "shot"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}}
                ]}
            ]
        }));
        let blocks = &cl["messages"][1]["content"][0]["content"];
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["source"]["media_type"], "image/png");
    }

    #[test]
    fn non_object_and_object_arguments_become_valid_tool_input() {
        let cl = openai_request_to_claude(&json!({
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "a", "type": "function", "function": {"name": "f", "arguments": "[1,2]"}},
                    {"id": "b", "type": "function", "function": {"name": "g", "arguments": {"x": 1}}}
                ]}
            ]
        }));
        let blocks = cl["messages"][1]["content"].as_array().unwrap();
        assert_eq!(blocks[0]["input"], json!({"value": [1, 2]}));
        assert_eq!(blocks[1]["input"], json!({"x": 1}));
    }

    #[test]
    fn legacy_function_call_and_function_role_pair_up() {
        let cl = openai_request_to_claude(&json!({
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": null,
                 "function_call": {"name": "get", "arguments": "{\"a\":1}"}},
                {"role": "function", "name": "get", "content": "42"}
            ]
        }));
        let msgs = cl["messages"].as_array().unwrap();
        assert_eq!(msgs[1]["content"][0]["type"], "tool_use");
        assert_eq!(msgs[1]["content"][0]["input"]["a"], 1);
        assert_eq!(
            msgs[2]["content"][0]["tool_use_id"],
            msgs[1]["content"][0]["id"]
        );
    }

    #[test]
    fn empty_turns_and_empty_text_blocks_are_dropped() {
        let cl = openai_request_to_claude(&json!({
            "messages": [
                {"role": "system", "content": ""},
                {"role": "user", "content": [
                    {"type": "text", "text": ""},
                    {"type": "input_text", "text": "hello"},
                    {"type": "input_image", "image_url": "https://x.test/i.png"}
                ]},
                {"role": "assistant", "content": null}
            ]
        }));
        assert!(cl.get("system").is_none());
        let msgs = cl["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["content"][0]["text"], "hello");
        assert_eq!(msgs[0]["content"][1]["type"], "image");
    }

    #[test]
    fn cache_tokens_are_counted_in_openai_usage() {
        let oai = claude_response_to_openai(&json!({
            "id": "msg_1", "content": [{"type": "text", "text": "hi"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "cache_read_input_tokens": 90,
                      "cache_creation_input_tokens": 5, "output_tokens": 3}
        }), "claude");
        assert_eq!(oai["usage"]["prompt_tokens"], 105);
        assert_eq!(oai["usage"]["total_tokens"], 108);
        assert_eq!(oai["usage"]["prompt_tokens_details"]["cached_tokens"], 90);
    }

    #[test]
    fn usage_counts_saturate_and_clamp_negative_legs() {
        let oai = claude_response_to_openai(
            &json!({
                "id": "msg_1", "content": [], "stop_reason": "end_turn",
                "usage": {"input_tokens": i64::MAX, "cache_read_input_tokens": 1,
                          "cache_creation_input_tokens": 1, "output_tokens": i64::MAX}
            }),
            "claude",
        );
        assert_eq!(oai["usage"]["prompt_tokens"], i64::MAX);
        assert_eq!(oai["usage"]["completion_tokens"], i64::MAX);
        assert_eq!(oai["usage"]["total_tokens"], i64::MAX);

        let oai = claude_response_to_openai(
            &json!({
                "id": "msg_1", "content": [], "stop_reason": "end_turn",
                "usage": {"input_tokens": -10, "cache_read_input_tokens": -90,
                          "cache_creation_input_tokens": 5, "output_tokens": -3}
            }),
            "claude",
        );
        assert_eq!(oai["usage"]["prompt_tokens"], 5);
        assert_eq!(oai["usage"]["completion_tokens"], 0);
        assert_eq!(oai["usage"]["total_tokens"], 5);
        assert_eq!(oai["usage"]["prompt_tokens_details"]["cached_tokens"], 0);
        assert_eq!(
            oai["usage"]["prompt_tokens_details"]["cache_creation_tokens"],
            5
        );
    }

    #[test]
    fn cached_tokens_are_split_out_of_claude_input_tokens() {
        let cl = openai_response_to_claude(&json!({
            "id": "chatcmpl-1",
            "choices": [{"finish_reason": "stop",
                         "message": {"role": "assistant", "content": "hi"}}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 3,
                      "prompt_tokens_details": {"cached_tokens": 90}}
        }), "claude");
        assert_eq!(cl["usage"]["input_tokens"], 10);
        assert_eq!(cl["usage"]["cache_read_input_tokens"], 90);
    }

    #[test]
    fn tool_calls_win_over_a_stop_finish_reason() {
        let cl = openai_response_to_claude(&json!({
            "id": "chatcmpl-1",
            "choices": [{"finish_reason": "stop", "message": {
                "role": "assistant", "content": null,
                "tool_calls": [{"id": "c1", "type": "function",
                                "function": {"name": "f", "arguments": "{}"}}]
            }}]
        }), "claude");
        assert_eq!(cl["stop_reason"], "tool_use");

        let oai = claude_response_to_openai(&json!({
            "id": "msg_1", "stop_reason": "end_turn",
            "content": [{"type": "tool_use", "id": "t1", "name": "f", "input": {}}]
        }), "claude");
        assert_eq!(oai["choices"][0]["finish_reason"], "tool_calls");
        assert!(oai["choices"][0]["message"]["content"].is_null());
    }

    #[test]
    fn context_window_exceeded_is_a_length_finish() {
        assert_eq!(
            claude_stop_to_finish_reason("model_context_window_exceeded"),
            "length"
        );
        assert_eq!(claude_stop_to_finish_reason("pause_turn"), "stop");
    }

    #[test]
    fn roxy1_structured_output_and_tool_choice_and_parallel_results() {
        let oai = json!({
            "model": "m", "max_tokens": 100,
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "call_1", "type": "function", "function": {"name": "a", "arguments": "{}"}},
                    {"id": "call_2", "type": "function", "function": {"name": "b", "arguments": "{}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "one"},
                {"role": "tool", "tool_call_id": "call_2", "content": "two", "is_error": true}
            ],
            "tools": [{"type": "function", "function": {"name": "a", "parameters": {"type": "object"}}}],
            "tool_choice": {"type": "function", "name": "a"},
            "response_format": {"type": "json_schema",
                "json_schema": {"name": "out", "schema": {"type": "object"}}}
        });
        let cl = openai_request_to_claude(&oai);
        assert_eq!(cl["tool_choice"], json!({"type": "tool", "name": "a"}));
        assert_eq!(cl["output_config"]["format"]["type"], "json_schema");
        let msgs = cl["messages"].as_array().unwrap();
        let results: Vec<_> = msgs.iter().filter(|m| {
            m["content"].as_array().is_some_and(|c| {
                c.iter().any(|b| b["type"] == "tool_result")
            })
        }).collect();
        assert_eq!(results.len(), 1, "parallel results coalesced: {msgs:?}");
        assert_eq!(results[0]["content"].as_array().unwrap().len(), 2);
        assert_eq!(results[0]["content"][1]["is_error"], true);

        let cl = json!({
            "model": "m", "max_tokens": 100,
            "messages": [{"role": "user", "content": "hi"}],
            "output_config": {"format": {"type": "json_schema", "schema": {"type": "object"}}},
            "top_k": 3
        });
        let oai = claude_request_to_openai(&cl);
        assert_eq!(oai["response_format"]["type"], "json_schema");
        assert_eq!(oai["top_k"], 3);
    }

    #[test]
    fn roxy1_claude_refusal_sets_openai_refusal() {
        let cl = json!({"id": "msg_1", "stop_reason": "refusal", "content": [],
            "usage": {"input_tokens": 1, "output_tokens": 0}});
        let oai = claude_response_to_openai(&cl, "m");
        assert_eq!(oai["choices"][0]["finish_reason"], "content_filter");
        assert!(oai["choices"][0]["message"]["refusal"].is_string());
    }

}
