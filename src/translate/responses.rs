//! `openai-responses ⇄ openai-chat` translation (parity:
//! `open-sse/translator/openai-responses/*`).

use serde_json::{json, Value};

/// Convert a Chat Completions request body into an OpenAI Responses body
/// (reverse direction, used when the upstream speaks `openai-responses`).
pub fn chat_request_to_responses(chat: &Value) -> Value {
    let mut out = json!({
        "model": chat.get("model").cloned().unwrap_or(json!("gpt-5")),
    });
    for key in [
        "temperature",
        "top_p",
        "user",
        "stream",
        "metadata",
        "tool_choice",
        "parallel_tool_calls",
    ] {
        if let Some(v) = chat.get(key) {
            if !v.is_null() {
                out[key] = v.clone();
            }
        }
    }
    // F6: Priority max_output_tokens > max_completion_tokens > max_tokens
    // (toResponses.ts:585-590).
    if let Some(mt) = chat
        .get("max_output_tokens")
        .or_else(|| chat.get("max_completion_tokens"))
        .or_else(|| chat.get("max_tokens"))
    {
        out["max_output_tokens"] = mt.clone();
    }
    // Chat tools use the nested {"type":"function","function":{...}} shape while
    // Responses expects the flat {"type":"function","name",...} shape. Dropping
    // them here silently disables tool calling on every openai-responses upstream
    // (the model then answers "I have no access to that tool").
    if let Some(tools) = chat.get("tools").and_then(|t| t.as_array()) {
        let flat: Vec<Value> = tools
            .iter()
            .map(|t| {
                let f = match t.get("function") {
                    Some(f) if t.get("type").and_then(Value::as_str) == Some("function") => f,
                    _ => return t.clone(),
                };
                let mut tool = json!({
                    "type": "function",
                    "name": f.get("name").cloned().unwrap_or(json!("")),
                });
                for key in ["description", "parameters", "strict"] {
                    if let Some(v) = f.get(key) {
                        if !v.is_null() {
                            tool[key] = v.clone();
                        }
                    }
                }
                tool
            })
            .collect();
        if !flat.is_empty() {
            out["tools"] = Value::Array(flat);
        }
    }
    // tool_choice: nested {function:{name}}, flat {name}, and
    // allowed_tools all name the forced tool(s) in different places.
    if let Some(tc) = chat.get("tool_choice") {
        let name = tc
            .pointer("/function/name")
            .or_else(|| tc.get("name"))
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty());
        if let Some(name) = name {
            out["tool_choice"] = json!({"type": "function", "name": name});
        } else if tc.get("type").and_then(Value::as_str) == Some("allowed_tools") {
            out["tool_choice"] = tc.clone();
        }
    }
    if let Some(v) = chat.get("top_logprobs") {
        out["top_logprobs"] = v.clone();
    }
    for key in [
        "service_tier",
        "prompt_cache_key",
        "prompt_cache_retention",
        "safety_identifier",
        "store",
    ] {
        if let Some(v) = chat.get(key) {
            if !v.is_null() {
                out[key] = v.clone();
            }
        }
    }
    if let Some(verbosity) = chat.get("verbosity") {
        if !verbosity.is_null() {
            // Merge with any text.format set below.
            let mut text = out.get("text").cloned().unwrap_or_else(|| json!({}));
            text["verbosity"] = verbosity.clone();
            out["text"] = text;
        }
    }
    if let Some(reasoning) = chat.get("reasoning") {
        out["reasoning"] = reasoning.clone();
    } else if let Some(effort) = chat.get("reasoning_effort") {
        out["reasoning"] = json!({"effort": effort});
    }
    // JSON mode: Chat spells it `response_format`, Responses spells it
    // `text.format` (with the schema fields flattened). Dropping it turned
    // a structured-output request into free-form prose.
    if let Some(format) = chat.get("response_format") {
        match format.get("type").and_then(Value::as_str) {
            Some("json_object") => {
                let mut text = out.get("text").cloned().unwrap_or_else(|| json!({}));
                text["format"] = json!({"type": "json_object"});
                out["text"] = text;
            }
            Some("json_schema") => {
                let inner = format.get("json_schema").cloned().unwrap_or(json!({}));
                let mut fmt = json!({"type": "json_schema"});
                for key in ["name", "schema", "strict", "description"] {
                    if let Some(v) = inner.get(key) {
                        fmt[key] = v.clone();
                    }
                }
                let mut text = out.get("text").cloned().unwrap_or_else(|| json!({}));
                text["format"] = fmt;
                out["text"] = text;
            }
            _ => {}
        }
    }

    let mut instructions: Vec<String> = Vec::new();
    let mut items: Vec<Value> = Vec::new();
    if let Some(arr) = chat.get("messages").and_then(|m| m.as_array()) {
        for msg in arr {
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("user");
            match role {
                "system" | "developer" => instructions.push(
                    crate::translate::openai_claude::flatten_content(&msg["content"]),
                ),
                "tool" => items.push(json!({
                    "type": "function_call_output",
                    "call_id": msg.get("tool_call_id").cloned().unwrap_or(json!("")),
                    "output": msg.get("content").cloned().unwrap_or(json!("")),
                })),
                "assistant" => {
                    if let Some(tcs) = msg.get("tool_calls").and_then(|t| t.as_array()) {
                        for tc in tcs {
                            items.push(json!({
                                "type": "function_call",
                                "call_id": tc.get("id").cloned().unwrap_or(json!("call_0")),
                                "name": tc.pointer("/function/name").cloned().unwrap_or(json!("")),
                                "arguments": tc.pointer("/function/arguments").cloned().unwrap_or(json!("{}")),
                            }));
                        }
                    }
                    if let Some(c) = msg.get("content") {
                        let text = crate::translate::openai_claude::flatten_content(c);
                        if !text.is_empty() {
                            items.push(json!({
                                "type": "message",
                                "role": "assistant",
                                "content": [{"type": "output_text", "text": text}]
                            }));
                        }
                    }
                }
                _ => {
                    let text = match msg.get("content") {
                        Some(Value::String(s)) => json!(s),
                        Some(Value::Array(parts)) => {
                            let mapped: Vec<Value> = parts
                                .iter()
                                .filter_map(|p| {
                                    let t = p.get("type").and_then(|x| x.as_str())?;
                                    match t {
                                        "text" => Some(json!({"type": "input_text", "text": p.get("text").cloned().unwrap_or(json!(""))})),
                                        "image_url" | "input_image" => {
                                            let mut part = json!({
                                                "type": "input_image",
                                                "image_url": p.pointer("/image_url/url").or_else(|| p.get("image_url")).cloned().unwrap_or(json!("")),
                                            });
                                            if let Some(detail) = p.pointer("/image_url/detail").or_else(|| p.get("detail")) {
                                                part["detail"] = detail.clone();
                                            }
                                            if let Some(file_id) = p.get("file_id").or_else(|| p.pointer("/image_url/file_id")) {
                                                part["file_id"] = file_id.clone();
                                            }
                                            Some(part)
                                        }
                                        "file" | "input_file" => {
                                            let file = p.get("file").unwrap_or(p);
                                            let mut part = json!({"type": "input_file"});
                                            for key in ["filename", "file_data", "file_url", "file_id"] {
                                                if let Some(v) = file.get(key).or_else(|| p.get(key)) {
                                                    part[key] = v.clone();
                                                }
                                            }
                                            Some(part)
                                        }
                                        "input_audio" | "audio" => Some(p.clone()),
                                        _ => None,
                                    }
                                })
                                .collect();
                            if mapped.len() == 1 && mapped[0]["type"] == "input_text" {
                                mapped[0]["text"].clone()
                            } else if mapped.is_empty() {
                                json!("")
                            } else {
                                Value::Array(mapped)
                            }
                        }
                        other => other.cloned().unwrap_or(json!("")),
                    };
                    items.push(json!({
                        "type": "message",
                        "role": role,
                        "content": text,
                    }));
                }
            }
        }
    }
    if !instructions.is_empty() {
        out["instructions"] = json!(instructions.join("\n"));
    }
    out["input"] = Value::Array(items);
    out
}

/// Convert an OpenAI Responses request body into a Chat Completions body.
///
/// Legacy 1-arg form: no provider hint ⇒ upstream's default shape (the
/// standard `[{ "type": "text", "text": .. }]` array survives untouched).
pub fn responses_request_to_chat(body: &Value) -> Value {
    responses_request_to_chat_for(body, false)
}

/// Same as [`responses_request_to_chat`] but scoped to a provider that
/// declared `requiresPlainStringContent` (open-sse/config/providers/
/// shared.ts:271-278). Only then does a lone text part collapse to a plain
/// string (openai-responses.ts:248, 1148-1161).
pub fn responses_request_to_chat_for(body: &Value, plain_string_content: bool) -> Value {
    let mut out = json!({
        "model": body.get("model").cloned().unwrap_or(json!("gpt-5")),
    });
    for key in [
        "temperature",
        "top_p",
        "user",
        "stream",
        "tools",
        "metadata",
        "parallel_tool_calls",
        "top_logprobs",
        // Chat has native equivalents for these Responses knobs;
        // dropping them silently changed tier/caching/safety/store
        // behaviour behind a 200. Wires that cannot honour them
        // 400 in unsupported_param_for_wire.
        "service_tier",
        "prompt_cache_key",
        "prompt_cache_retention",
        "safety_identifier",
        "store",
    ] {
        if let Some(v) = body.get(key) {
            if !v.is_null() {
                out[key] = v.clone();
            }
        }
    }
    // F7: same precedence on the way back (toResponses.ts:585-590).
    if let Some(mot) = body
        .get("max_output_tokens")
        .or_else(|| body.get("max_completion_tokens"))
        .or_else(|| body.get("max_tokens"))
    {
        out["max_tokens"] = mot.clone();
    }
    // Responses tool_choice is flat {type:function,name}; Chat wants
    // nested {type:function,function:{name}}. Forwarding flat verbatim
    // was rejected / ignored by chat upstreams.
    if let Some(tc) = body.get("tool_choice") {
        out["tool_choice"] = match tc {
            Value::String(_) => tc.clone(),
            Value::Object(_) => {
                let name = tc
                    .get("name")
                    .or_else(|| tc.pointer("/function/name"))
                    .and_then(Value::as_str)
                    .filter(|n| !n.is_empty());
                match (tc.get("type").and_then(Value::as_str), name) {
                    (Some("allowed_tools"), _) => tc.clone(),
                    (_, Some(name)) => {
                        json!({"type": "function", "function": {"name": name}})
                    }
                    (Some("required"), _) => json!("required"),
                    (Some("none"), _) => json!("none"),
                    _ => json!("auto"),
                }
            }
            _ => tc.clone(),
        };
    }
    if body.get("top_logprobs").is_some() {
        out["logprobs"] = json!(true);
    }
    // One reasoning spelling only: emitting both the Responses
    // object and reasoning_effort made strict chat upstreams 400
    // on the unknown object, and lenient ones guess precedence.
    // Chat's native form is reasoning_effort. (summary is honoured
    // on the way back: upstream reasoning returns as the summary.)
    if let Some(effort) = body
        .pointer("/reasoning/effort")
        .and_then(Value::as_str)
        .filter(|e| !e.is_empty())
    {
        out["reasoning_effort"] = json!(effort);
    }
    if let Some(verbosity) = body.pointer("/text/verbosity") {
        if !verbosity.is_null() {
            out["verbosity"] = verbosity.clone();
        }
    }
    if let Some(format) = body.pointer("/text/format") {
        match format.get("type").and_then(Value::as_str) {
            Some("json_object") => {
                out["response_format"] = json!({"type": "json_object"});
            }
            Some("json_schema") => {
                let mut inner = json!({});
                for key in ["name", "schema", "strict", "description"] {
                    if let Some(v) = format.get(key) {
                        inner[key] = v.clone();
                    }
                }
                out["response_format"] =
                    json!({"type": "json_schema", "json_schema": inner});
            }
            _ => {}
        }
    }
    // Responses tools use a flat {"type":"function","name":...} shape; convert.
    if let Some(tools) = body.get("tools").and_then(|t| t.as_array()) {
        let chat_tools: Vec<Value> = tools
            .iter()
            .map(|t| {
                if t.get("type").and_then(|x| x.as_str()) == Some("function")
                    && t.get("function").is_none()
                {
                    let mut f = json!({"name": t.get("name").cloned().unwrap_or(json!(""))});
                    if let Some(d) = t.get("description") {
                        f["description"] = d.clone();
                    }
                    if let Some(p) = t.get("parameters") {
                        f["parameters"] = p.clone();
                    }
                    if let Some(strict) = t.get("strict") {
                        f["strict"] = strict.clone();
                    }
                    json!({"type": "function", "function": f})
                } else {
                    t.clone()
                }
            })
            .collect();
        if !chat_tools.is_empty() {
            out["tools"] = Value::Array(chat_tools);
        }
    }

    let mut messages: Vec<Value> = Vec::new();
    if let Some(instr) = body.get("instructions") {
        if !instr.is_null() {
            messages.push(json!({"role": "system", "content": instr}));
        }
    }
    match body.get("input") {
        Some(Value::String(s)) => messages.push(json!({"role": "user", "content": s})),
        Some(Value::Array(items)) => {
            for item in items {
                let itype = item
                    .get("type")
                    .and_then(|t| t.as_str())
                    .unwrap_or("message");
                match itype {
                    "message" => {
                        let role = item.get("role").and_then(|r| r.as_str()).unwrap_or("user");
                        let content = match item.get("content") {
                            Some(Value::String(s)) => json!(s),
                            Some(Value::Array(parts)) => {
                                let mapped: Vec<Value> = parts
                                    .iter()
                                    .filter_map(|p| {
                                        let ptype = p.get("type").and_then(|x| x.as_str())?;
                                        match ptype {
                                            "input_text" | "output_text" | "text" => Some(
                                                json!({"type": "text", "text": p.get("text").cloned().unwrap_or(json!(""))}),
                                            ),
                                            "input_image" => {
                                                let mut image_url = json!({"url": p.pointer("/image_url").cloned().unwrap_or(json!(""))});
                                                if let Some(detail) = p.get("detail") {
                                                    image_url["detail"] = detail.clone();
                                                }
                                                if let Some(file_id) = p.get("file_id") {
                                                    image_url["file_id"] = file_id.clone();
                                                }
                                                Some(json!({"type": "image_url", "image_url": image_url}))
                                            }
                                            "input_file" => Some(json!({
                                                "type": "file",
                                                "file": {
                                                    "filename": p.get("filename").cloned().unwrap_or(json!("document.pdf")),
                                                    "file_data": p.get("file_data").or_else(|| p.get("file_data_url")).cloned().unwrap_or(Value::Null),
                                                    "file_url": p.get("file_url").cloned().unwrap_or(Value::Null),
                                                    "file_id": p.get("file_id").cloned().unwrap_or(Value::Null),
                                                }
                                            })),
                                            "input_audio" | "audio" => Some(p.clone()),
                                            _ => None,
                                        }
                                    })
                                    .collect();
                                if mapped.len() == 1
                                    && mapped[0]["type"] == "text"
                                    && mapped[0]["text"].is_string()
                                    && plain_string_content
                                {
                                    mapped[0]["text"].clone()
                                } else if mapped.is_empty() {
                                    json!("")
                                } else {
                                    Value::Array(mapped)
                                }
                            }
                            other => other.cloned().unwrap_or(json!("")),
                        };
                        messages.push(json!({"role": role, "content": content}));
                    }
                    "function_call" => {
                        messages.push(json!({
                            "role": "assistant",
                            "tool_calls": [{
                                "id": item.get("call_id").cloned().unwrap_or(item.get("id").cloned().unwrap_or(json!("call_0"))),
                                "type": "function",
                                "function": {
                                    "name": item.get("name").cloned().unwrap_or(json!("")),
                                    "arguments": item.get("arguments").cloned().unwrap_or(json!("{}")),
                                }
                            }]
                        }));
                    }
                    "function_call_output" => {
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": item.get("call_id").cloned().unwrap_or(json!("")),
                            "content": item.get("output").cloned().unwrap_or(json!("")),
                        }));
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    out["messages"] = Value::Array(messages);
    out
}

/// Convert an OpenAI Responses JSON object into a canonical Chat Completion.
/// Responses and Chat use different top-level envelopes even when they share
/// the same model, so treating a Responses object as a Chat object yields an
/// empty assistant message.
pub fn responses_response_to_chat(body: &Value, model: &str) -> Value {
    let mut text = String::new();
    let mut refusal = String::new();
    let mut reasoning = String::new();
    let mut annotations: Vec<Value> = Vec::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    if let Some(output) = body.get("output").and_then(|v| v.as_array()) {
        for item in output {
            match item.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                "message" => {
                    if let Some(content) = item.get("content").and_then(|v| v.as_array()) {
                        for part in content {
                            if part.get("type").and_then(|v| v.as_str()) == Some("refusal") {
                                if let Some(value) = part.get("refusal").and_then(|v| v.as_str()) {
                                    refusal.push_str(value);
                                }
                            }
                            if part.get("type").and_then(|v| v.as_str()) == Some("output_text") {
                                if let Some(value) = part.get("text").and_then(|v| v.as_str()) {
                                    text.push_str(value);
                                }
                                annotations.extend(message_annotations(part));
                            }
                        }
                    }
                }
                "reasoning" => {
                    if let Some(summary) = item.get("summary").and_then(|v| v.as_array()) {
                        for part in summary {
                            if let Some(value) = part.get("text").and_then(|v| v.as_str()) {
                                reasoning.push_str(value);
                            }
                        }
                    }
                }
                "function_call" => {
                    let id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .cloned()
                        .unwrap_or(json!("call_0"));
                    tool_calls.push(json!({
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": item.get("name").cloned().unwrap_or(json!("")),
                            "arguments": item.get("arguments").cloned().unwrap_or(json!("{}")),
                        }
                    }));
                }
                _ => {}
            }
        }
    }
    let mut message = json!({"role": "assistant"});
    if !text.is_empty() {
        message["content"] = json!(text);
    }
    if !refusal.is_empty() {
        message["refusal"] = json!(refusal);
        if message.get("content").is_none() {
            message["content"] = Value::Null;
        }
    }
    if !reasoning.is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    if !tool_calls.is_empty() {
        message["tool_calls"] = Value::Array(tool_calls);
    }
    if !annotations.is_empty() {
        message["annotations"] = Value::Array(annotations);
    }
    let status = body
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("completed");
    let finish = if message.get("tool_calls").is_some() {
        "tool_calls"
    } else if status == "incomplete"
        || body
            .pointer("/incomplete_details/reason")
            .and_then(|v| v.as_str())
            == Some("max_output_tokens")
    {
        "length"
    } else if status == "failed" {
        "content_filter"
    } else {
        "stop"
    };
    let usage = body.get("usage").cloned().unwrap_or(json!({}));
    let id = body
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("resp-omniroute");
    json!({
        "id": format!("chatcmpl-{}", id.trim_start_matches("resp_")),
        "object": "chat.completion",
        "created": body.get("created_at").cloned().unwrap_or_else(|| json!(now_unix())),
        "model": model,
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": responses_usage_to_chat(&usage)
    })
}


/// Chat usage -> Responses usage, preserving cached/reasoning detail
/// legs instead of dropping them at the dialect boundary.
fn chat_usage_to_responses(usage: &Value) -> Value {
    let mut out = json!({
        "input_tokens": usage.get("prompt_tokens").cloned().unwrap_or(json!(0)),
        "output_tokens": usage.get("completion_tokens").cloned().unwrap_or(json!(0)),
        "total_tokens": usage.get("total_tokens").cloned().unwrap_or(json!(0)),
    });
    if let Some(cached) = usage.pointer("/prompt_tokens_details/cached_tokens") {
        out["input_tokens_details"] = json!({"cached_tokens": cached});
    }
    if let Some(reasoning) = usage.pointer("/completion_tokens_details/reasoning_tokens") {
        out["output_tokens_details"] = json!({"reasoning_tokens": reasoning});
    }
    out
}

/// Responses usage -> Chat usage, preserving cached/reasoning details.
fn responses_usage_to_chat(usage: &Value) -> Value {
    let mut out = json!({
        "prompt_tokens": usage.get("input_tokens").cloned().unwrap_or(json!(0)),
        "completion_tokens": usage.get("output_tokens").cloned().unwrap_or(json!(0)),
        "total_tokens": usage.get("total_tokens").cloned().unwrap_or(json!(0)),
    });
    if let Some(cached) = usage.pointer("/input_tokens_details/cached_tokens") {
        out["prompt_tokens_details"] = json!({"cached_tokens": cached});
    }
    if let Some(reasoning) = usage.pointer("/output_tokens_details/reasoning_tokens") {
        out["completion_tokens_details"] = json!({"reasoning_tokens": reasoning});
    }
    out
}

/// Build the `response` skeleton shared by SSE events.
pub fn response_skeleton(response_id: &str, model: &str, created: i64) -> Value {
    json!({
        "id": response_id,
        "object": "response",
        "created_at": created,
        "status": "in_progress",
        "model": model,
        "output": [],
        "error": Value::Null,
        "incomplete_details": Value::Null,
        "usage": Value::Null,
    })
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// A Responses id must be unique per response and `resp_`-shaped; the
/// model name (or a constant) made every response identical and broke
/// client-side correlation / previous_response_id chaining.
pub fn new_response_id() -> String {
    format!("resp_{}", uuid::Uuid::new_v4().simple())
}

fn response_id_for(_chat: &Value) -> String {
    // Always mint: deriving from the upstream chat id reuses the
    // response id whenever the upstream reuses its own (mocks, some
    // local servers), breaking client correlation/chaining.
    new_response_id()
}

/// Item id unique to this response (constants collided across
/// responses in client-side stores).
fn item_id(prefix: &str, response_id: &str) -> String {
    format!("{prefix}_{}", response_id.trim_start_matches("resp_"))
}


/// Normalize citation/annotation shapes from every upstream dialect
/// into OpenAI annotation objects. Anthropic citations
/// (`web_search_result_location` / `char_location` / `page_location`
/// / `content_block_location`), Gemini `citationMetadata` sources
/// (`uri`/`startIndex`/`endIndex`) and OpenAI `url_citation` all
/// become `{type:"url_citation", url_citation:{url,title,
/// start_index,end_index,...}}`, preserving dialect extras
/// (`cited_text`, `encrypted_index`, document indices, license) so
/// attribution clients lose nothing. Shapes with no URL (Gemini
/// grounding, file citations) pass through verbatim rather than
/// being dropped for not fitting the url_citation mould.
pub fn normalize_annotations(value: &Value) -> Vec<Value> {
    let items: Vec<Value> = match value {
        Value::Array(a) => a.clone(),
        Value::Object(o) => {
            if let Some(sources) = o
                .get("citationSources")
                .or_else(|| o.get("citation_sources"))
                .and_then(Value::as_array)
            {
                sources.clone()
            } else {
                vec![value.clone()]
            }
        }
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for item in items {
        if item.get("type").and_then(Value::as_str) == Some("url_citation")
            && item.get("url_citation").is_some()
        {
            out.push(item);
            continue;
        }
        let url = item
            .get("url")
            .or_else(|| item.get("uri"))
            .or_else(|| item.pointer("/url_citation/url"))
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty());
        let Some(url) = url else {
            // Grounding/file/other annotation shapes: keep verbatim.
            if item.is_object() {
                out.push(item);
            }
            continue;
        };
        let mut citation = json!({"url": url});
        let title = item
            .get("title")
            .or_else(|| item.pointer("/url_citation/title"))
            .and_then(Value::as_str)
            .unwrap_or("");
        citation["title"] = json!(title);
        for (dst, keys) in [
            ("start_index", &["start_index", "startIndex", "start_char_index"][..]),
            ("end_index", &["end_index", "endIndex", "end_char_index"][..]),
        ] {
            let v = keys
                .iter()
                .find_map(|k| item.get(k).and_then(Value::as_i64))
                .unwrap_or(0);
            citation[dst] = json!(v);
        }
        for key in [
            "cited_text",
            "encrypted_index",
            "document_index",
            "document_title",
            "start_page_number",
            "end_page_number",
            "start_block_index",
            "end_block_index",
            "license",
            "publication_date",
        ] {
            if let Some(v) = item.get(key) {
                if !v.is_null() {
                    citation[key] = v.clone();
                }
            }
        }
        if let Some(ty) = item.get("type").and_then(Value::as_str) {
            if ty != "url_citation" {
                citation["source_type"] = json!(ty);
            }
        }
        out.push(json!({"type": "url_citation", "url_citation": citation}));
    }
    out
}

/// Annotations carried by a Chat message/delta in any dialect:
/// `annotations` (OpenAI/Gemini grounding) plus `citations`
/// (Anthropic array or Gemini citationMetadata object).
pub fn message_annotations(message: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(a) = message.get("annotations") {
        out.extend(normalize_annotations(a));
    }
    if let Some(c) = message.get("citations") {
        out.extend(normalize_annotations(c));
    }
    out
}

/// Convert a Chat Completions response into an OpenAI Responses object.
pub fn chat_response_to_responses(chat: &Value, model: &str) -> Value {
    let choice = chat
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|c| c.first())
        .cloned()
        .unwrap_or(json!({}));
    let message = choice.get("message").cloned().unwrap_or(json!({}));
    let text = message
        .get("content")
        .and_then(|c| c.as_str())
        .unwrap_or("");
    let usage = chat.get("usage").cloned().unwrap_or(json!({}));
    let finish = choice
        .get("finish_reason")
        .and_then(|f| f.as_str())
        .unwrap_or("stop");
    let incomplete_reason = match finish {
        "length" => Some("max_output_tokens"),
        "content_filter" => Some("content_filter"),
        _ => None,
    };
    let response_id = response_id_for(chat);
    let mut output: Vec<Value> = Vec::new();
    if let Some(reasoning) = message
        .get("reasoning_content")
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
    {
        output.push(json!({
            "type": "reasoning",
            "id": item_id("rs", &response_id),
            "summary": [{"type": "summary_text", "text": reasoning}],
            "status": "completed"
        }));
    }
    let annotations = message_annotations(&message);
    if !text.is_empty() || !annotations.is_empty() {
        output.push(json!({
            "type": "message",
            "id": item_id("msg", &response_id),
            "role": "assistant",
            "status": "completed",
            "content": [{"type": "output_text", "text": text, "annotations": annotations}]
        }));
    }
    if let Some(refusal) = message
        .get("refusal")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
    {
        output.push(json!({
            "type": "message",
            "id": item_id("msg_refusal", &response_id),
            "role": "assistant",
            "status": "completed",
            "content": [{"type": "refusal", "refusal": refusal}]
        }));
    }
    if let Some(tcs) = message.get("tool_calls").and_then(|t| t.as_array()) {
        for (i, tc) in tcs.iter().enumerate() {
            let f = tc.get("function").cloned().unwrap_or(json!({}));
            output.push(json!({
                "type": "function_call",
                "id": format!("fc_{}_{i}", response_id.trim_start_matches("resp_")),
                "call_id": tc.get("id").cloned().unwrap_or(json!("call_0")),
                "name": f.get("name").cloned().unwrap_or(json!("")),
                "arguments": f.get("arguments").cloned().unwrap_or(json!("{}")),
                "status": "completed",
            }));
        }
    }
    json!({
        "id": response_id,
        "object": "response",
        "created_at": chat.get("created").and_then(Value::as_i64).filter(|c| *c > 0).unwrap_or_else(now_unix),
        "status": if incomplete_reason.is_some() { "incomplete" } else { "completed" },
        "model": model,
        "output": output,
        "usage": chat_usage_to_responses(&usage),
        "incomplete_details": incomplete_reason.map(|reason| json!({"reason": reason})).unwrap_or(Value::Null),
        "error": Value::Null,
    })
}

/// Convert Responses SSE events into canonical OpenAI Chat chunks.
#[derive(Default)]
pub struct ResponsesToOpenaiStream {
    pub response_id: String,
    pub model: String,
    pub created: i64,
    role_sent: bool,
    next_tool: i64,
    tool_indexes: std::collections::HashMap<String, i64>,
    has_tool: bool,
    /// Set when distinct tool ids exceed the retention cap.
    pub overflowed: bool,
}

impl ResponsesToOpenaiStream {
    pub fn translate(&mut self, event: &crate::sse::SseEvent) -> Vec<Value> {
        let Ok(data) = serde_json::from_str::<Value>(&event.data) else {
            return Vec::new();
        };
        let kind = event
            .event
            .as_deref()
            .or_else(|| data.get("type").and_then(|v| v.as_str()))
            .unwrap_or("");
        let response = data.get("response").unwrap_or(&data);
        if self.response_id.is_empty() {
            self.response_id = response
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("resp-omniroute")
                .to_string();
            self.model = response
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            self.created = response
                .get("created_at")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
        }
        let id = if self.response_id.starts_with("chatcmpl-") {
            self.response_id.clone()
        } else {
            format!("chatcmpl-{}", self.response_id.trim_start_matches("resp_"))
        };
        match kind {
            "response.created" | "response.in_progress" => {
                if self.role_sent {
                    Vec::new()
                } else {
                    self.role_sent = true;
                    vec![crate::translate::gemini::openai_chunk(
                        &id,
                        self.created,
                        &self.model,
                        json!({"role": "assistant"}),
                        None,
                    )]
                }
            }
            "response.output_text.delta" => {
                let value = data.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                if value.is_empty() {
                    Vec::new()
                } else {
                    self.role_sent = true;
                    vec![crate::translate::gemini::openai_chunk(
                        &id,
                        self.created,
                        &self.model,
                        json!({"content": value}),
                        None,
                    )]
                }
            }
            "response.output_text.annotation.added" => {
                let annotation = data.get("annotation").cloned().unwrap_or(Value::Null);
                let annotations = normalize_annotations(&Value::Array(vec![annotation]));
                if annotations.is_empty() {
                    Vec::new()
                } else {
                    vec![crate::translate::gemini::openai_chunk(
                        &id,
                        self.created,
                        &self.model,
                        json!({"annotations": annotations}),
                        None,
                    )]
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                let value = data.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                if value.is_empty() {
                    Vec::new()
                } else {
                    vec![crate::translate::gemini::openai_chunk(
                        &id,
                        self.created,
                        &self.model,
                        json!({"reasoning_content": value}),
                        None,
                    )]
                }
            }
            "response.output_item.added" => {
                let item = data.get("item").unwrap_or(&Value::Null);
                if item.get("type").and_then(|v| v.as_str()) != Some("function_call") {
                    return Vec::new();
                }
                let item_id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                // `id` (fc_…) keys the argument deltas; `call_id` (call_…) is what
                // the follow-up function_call_output must echo. OpenAI's
                // tool_calls[].id is the call id, so surface that one to the client
                // and keep the item id as a lookup alias.
                let call_id = item
                    .get("call_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(item_id.as_str())
                    .to_string();
                if self.tool_indexes.len() >= MAX_STREAM_TOOLS * 2 {
                    self.overflowed = true;
                    return Vec::new();
                }
                let index = self.next_tool;
                self.next_tool += 1;
                self.tool_indexes.insert(item_id, index);
                self.tool_indexes.insert(call_id.clone(), index);
                self.has_tool = true;
                vec![crate::translate::gemini::openai_chunk(
                    &id,
                    self.created,
                    &self.model,
                    json!({"tool_calls": [{"index": index, "id": call_id, "type": "function", "function": {"name": item.get("name").cloned().unwrap_or(json!("")), "arguments": ""}}]}),
                    None,
                )]
            }
            "response.function_call_arguments.delta" => {
                let item_id = data
                    .get("item_id")
                    .or_else(|| data.get("call_id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if !self.tool_indexes.contains_key(item_id)
                    && self.tool_indexes.len() >= MAX_STREAM_TOOLS * 2
                {
                    self.overflowed = true;
                    return Vec::new();
                }
                let index = *self
                    .tool_indexes
                    .entry(item_id.to_string())
                    .or_insert_with(|| {
                        let i = self.next_tool;
                        self.next_tool += 1;
                        i
                    });
                let value = data.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                vec![crate::translate::gemini::openai_chunk(
                    &id,
                    self.created,
                    &self.model,
                    json!({"tool_calls": [{"index": index, "function": {"arguments": value}}]}),
                    None,
                )]
            }
            "response.completed" | "response.incomplete" | "response.failed" => {
                let finish = if kind == "response.incomplete" {
                    "length"
                } else if self.has_tool {
                    "tool_calls"
                } else {
                    "stop"
                };
                let mut chunk = crate::translate::gemini::openai_chunk(
                    &id,
                    self.created,
                    &self.model,
                    json!({}),
                    Some(finish.to_string()),
                );
                if let Some(usage) = response.get("usage") {
                    chunk["usage"] = responses_usage_to_chat(usage);
                }
                vec![chunk]
            }
            _ => Vec::new(),
        }
    }
}

/// Stateful driver that turns openai chat chunks into responses SSE events.
#[derive(Debug)]
struct ResponseToolStream {
    output_index: i64,
    item_id: String,
    call_id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
pub struct ResponsesStreamState {
    pub started: bool,
    pub text: String,
    pub seq: i64,
    created: i64,
    model: String,
    /// The thinking stream. Chat chunks carry it as `delta.reasoning_content`;
    /// the Responses dialect exposes it as a reasoning output item whose
    /// summary text is streamed as `reasoning_summary_text.delta`. Dropping it
    /// here meant every thinking model answered through the Responses
    /// endpoint with its reasoning silently absent — while the same request
    /// against /v1/chat/completions showed it.
    reasoning: String,
    reasoning_output_index: Option<i64>,
    message_output_index: Option<i64>,
    annotations: Vec<Value>,
    next_output_index: i64,
    tools: std::collections::BTreeMap<i64, ResponseToolStream>,
    usage: Option<Value>,
    finish_reason: Option<String>,
    /// Bytes retained in text/reasoning/tool arguments for the terminal
    /// frames; bounded so a long stream cannot grow this without limit.
    retained: usize,
    /// Set past the retention cap or tool-count cap; the pump fails the
    /// turn instead of delivering a truncated terminal frame.
    pub overflowed: bool,
}

/// Retention cap for one streamed reply's terminal-frame copy.
pub const MAX_STREAM_RETAINED_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_STREAM_TOOLS: usize = 1024;

impl ResponsesStreamState {
    /// Produce responses-format SSE event values for one openai chat chunk.
    /// `end_stream` finalizes the response. Returned values are serialized as
    /// `event: <type>\ndata: <json>` frames by the caller.
    pub fn translate_chunk(
        &mut self,
        chunk: &Value,
        end_stream: bool,
        response_id: &str,
    ) -> Vec<Value> {
        let mut out = Vec::new();
        // sequence_number starts at 0 and increments per event; the
        // response object itself carries no sequence_number field.
        let mut seq = || {
            let current = self.seq;
            self.seq += 1;
            current
        };
        let model = chunk
            .get("model")
            .and_then(|m| m.as_str())
            .unwrap_or("unknown")
            .to_string();
        if self.model.is_empty() && model != "unknown" {
            self.model = model.clone();
        }
        if let Some(usage) = chunk.get("usage").filter(|value| value.is_object()) {
            self.usage = Some(usage.clone());
        }

        if self.created == 0 {
            self.created = chunk
                .get("created")
                .and_then(|c| c.as_i64())
                .filter(|c| *c > 0)
                .unwrap_or_else(now_unix);
        }
        if !self.started && !end_stream {
            self.started = true;
            let resp = response_skeleton(response_id, &model, self.created);
            out.push(
                json!({"type": "response.created", "sequence_number": seq(), "response": resp}),
            );
            let resp = response_skeleton(response_id, &model, self.created);
            out.push(
                json!({"type": "response.in_progress", "sequence_number": seq(), "response": resp}),
            );
        }

        if let Some(choice) = chunk.pointer("/choices/0") {
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                self.finish_reason = Some(reason.to_string());
            }
            // Citations/annotations ride the delta (OpenAI), the
            // message (folded chunks), or a citations field
            // (Anthropic/Gemini dialects): collect all, emit
            // annotation.added when the message item is open, and
            // carry the full set on the terminal frames.
            let mut new_annotations = Vec::new();
            if let Some(delta) = choice.get("delta") {
                new_annotations.extend(message_annotations(delta));
            }
            if let Some(message) = choice.get("message") {
                new_annotations.extend(message_annotations(message));
            }
            for annotation in new_annotations {
                if self.annotations.contains(&annotation) {
                    continue;
                }
                let annotation_index = self.annotations.len() as i64;
                self.annotations.push(annotation.clone());
                if let Some(output_index) = self.message_output_index {
                    out.push(json!({
                        "type": "response.output_text.annotation.added",
                        "item_id": item_id("msg", response_id),
                        "output_index": output_index,
                        "content_index": 0,
                        "annotation_index": annotation_index,
                        "sequence_number": seq(),
                        "annotation": annotation
                    }));
                }
            }
            // Thinking precedes content: open the reasoning item on the first
            // reasoning delta and stream its summary text.
            if let Some(reason) = choice
                .pointer("/delta/reasoning_content")
                .or_else(|| choice.pointer("/delta/reasoning"))
                .and_then(|c| c.as_str())
            {
                let output_index = if let Some(index) = self.reasoning_output_index {
                    index
                } else {
                    let index = self.next_output_index;
                    self.next_output_index += 1;
                    self.reasoning_output_index = Some(index);
                    out.push(json!({
                        "type": "response.output_item.added",
                        "output_index": index,
                        "sequence_number": seq(),
                        "item": {"type": "reasoning", "id": item_id("rs", response_id), "status": "in_progress", "summary": []}
                    }));
                    out.push(json!({
                        "type": "response.reasoning_summary_part.added",
                        "item_id": item_id("rs", response_id),
                        "output_index": index,
                        "part_index": 0,
                        "sequence_number": seq(),
                        "part": {"type": "summary_text", "text": ""}
                    }));
                    index
                };
                if reason.len() > MAX_STREAM_RETAINED_BYTES.saturating_sub(self.retained) {
                    self.overflowed = true;
                } else {
                    self.retained += reason.len();
                    self.reasoning.push_str(reason);
                }
                out.push(json!({
                    "type": "response.reasoning_summary_text.delta",
                    "item_id": item_id("rs", response_id),
                    "output_index": output_index,
                    "part_index": 0,
                    "sequence_number": seq(),
                    "delta": reason
                }));
            }
            if let Some(text) = choice
                .pointer("/delta/content")
                .and_then(|c| c.as_str())
                .filter(|t| !t.is_empty())
                .or_else(|| choice.pointer("/delta/refusal").and_then(|c| c.as_str()))
            {
                if !text.is_empty() {
                    let output_index = if let Some(index) = self.message_output_index {
                        index
                    } else {
                        let index = self.next_output_index;
                        self.next_output_index += 1;
                        self.message_output_index = Some(index);
                        out.push(json!({
                            "type": "response.output_item.added",
                            "output_index": index,
                            "sequence_number": seq(),
                            "item": {"type": "message", "id": item_id("msg", response_id), "role": "assistant", "status": "in_progress", "content": []}
                        }));
                        out.push(json!({
                            "type": "response.content_part.added",
                            "item_id": item_id("msg", response_id),
                            "output_index": index,
                            "content_index": 0,
                            "sequence_number": seq(),
                            "part": {"type": "output_text", "text": "", "annotations": []}
                        }));
                        index
                    };
                    if text.len() > MAX_STREAM_RETAINED_BYTES.saturating_sub(self.retained) {
                        self.overflowed = true;
                    } else {
                        self.retained += text.len();
                        self.text.push_str(text);
                    }
                    out.push(json!({
                        "type": "response.output_text.delta",
                        "item_id": item_id("msg", response_id),
                        "output_index": output_index,
                        "content_index": 0,
                        "sequence_number": seq(),
                        "delta": text
                    }));
                }
            }
            if let Some(tool_calls) = choice
                .pointer("/delta/tool_calls")
                .and_then(Value::as_array)
            {
                for tool_call in tool_calls {
                    let tool_index = tool_call.get("index").and_then(Value::as_i64).unwrap_or(0);
                    if !self.tools.contains_key(&tool_index) && self.tools.len() >= MAX_STREAM_TOOLS {
                        self.overflowed = true;
                    }
                    if !self.tools.contains_key(&tool_index) && !self.overflowed {
                        let call_id = tool_call
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|id| !id.is_empty())
                            .unwrap_or("call_0")
                            .to_string();
                        let item_id = if call_id.starts_with("fc_") {
                            call_id.clone()
                        } else {
                            format!("fc_{call_id}")
                        };
                        let name = tool_call
                            .pointer("/function/name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let output_index = self.next_output_index;
                        self.next_output_index += 1;
                        self.tools.insert(
                            tool_index,
                            ResponseToolStream {
                                output_index,
                                item_id: item_id.clone(),
                                call_id: call_id.clone(),
                                name: name.clone(),
                                arguments: String::new(),
                            },
                        );
                        out.push(json!({
                            "type": "response.output_item.added",
                            "output_index": output_index,
                            "sequence_number": seq(),
                            "item": {"type": "function_call", "id": item_id, "call_id": call_id, "name": name, "arguments": "", "status": "in_progress"}
                        }));
                    }
                    if let Some(arguments) = tool_call
                        .pointer("/function/arguments")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                    {
                        let retained = if arguments.len()
                            > MAX_STREAM_RETAINED_BYTES.saturating_sub(self.retained)
                        {
                            self.overflowed = true;
                            false
                        } else {
                            self.retained += arguments.len();
                            true
                        };
                        if let Some(tool) = self.tools.get_mut(&tool_index) {
                            if retained {
                                tool.arguments.push_str(arguments);
                            }
                            out.push(json!({
                                "type": "response.function_call_arguments.delta",
                                "item_id": tool.item_id,
                                "output_index": tool.output_index,
                                "sequence_number": seq(),
                                "delta": arguments
                            }));
                        }
                    }
                }
            }
        }

        if end_stream {
            let incomplete_reason = match self.finish_reason.as_deref() {
                Some("length") => Some("max_output_tokens"),
                Some("content_filter") => Some("content_filter"),
                _ => None,
            };
            let item_status = if incomplete_reason.is_some() {
                "incomplete"
            } else {
                "completed"
            };
            if let Some(output_index) = self.reasoning_output_index {
                out.push(json!({
                    "type": "response.reasoning_summary_text.done",
                    "item_id": item_id("rs", response_id),
                    "output_index": output_index,
                    "part_index": 0,
                    "sequence_number": seq(),
                    "text": self.reasoning
                }));
                out.push(json!({
                    "type": "response.reasoning_summary_part.done",
                    "item_id": item_id("rs", response_id),
                    "output_index": output_index,
                    "part_index": 0,
                    "sequence_number": seq(),
                    "part": {"type": "summary_text", "text": self.reasoning}
                }));
                out.push(json!({
                    "type": "response.output_item.done",
                    "output_index": output_index,
                    "sequence_number": seq(),
                    "item": {"type": "reasoning", "id": item_id("rs", response_id), "status": item_status, "summary": [{"type": "summary_text", "text": self.reasoning}]}
                }));
            }
            if let Some(output_index) = self.message_output_index {
                out.push(json!({
                    "type": "response.output_text.done",
                    "item_id": item_id("msg", response_id),
                    "output_index": output_index,
                    "content_index": 0,
                    "sequence_number": seq(),
                    "text": self.text
                }));
                out.push(json!({
                    "type": "response.output_item.done",
                    "output_index": output_index,
                    "sequence_number": seq(),
                    "item": {"type": "message", "id": item_id("msg", response_id), "role": "assistant", "status": item_status, "content": [{"type": "output_text", "text": self.text, "annotations": self.annotations}]}
                }));
            }
            for tool in self.tools.values() {
                out.push(json!({
                    "type": "response.function_call_arguments.done",
                    "item_id": tool.item_id,
                    "output_index": tool.output_index,
                    "sequence_number": seq(),
                    "arguments": tool.arguments
                }));
                out.push(json!({
                    "type": "response.output_item.done",
                    "output_index": tool.output_index,
                    "sequence_number": seq(),
                    "item": {"type": "function_call", "id": tool.item_id, "call_id": tool.call_id, "name": tool.name, "arguments": tool.arguments, "status": item_status}
                }));
            }
            let mut resp = response_skeleton(
                response_id,
                if self.model.is_empty() {
                    &model
                } else {
                    &self.model
                },
                if self.created > 0 { self.created } else { now_unix() },
            );
            resp["status"] = json!(if incomplete_reason.is_some() {
                "incomplete"
            } else {
                "completed"
            });
            if let Some(reason) = incomplete_reason {
                resp["incomplete_details"] = json!({"reason": reason});
            }
            let mut output = Vec::new();
            if self.reasoning_output_index.is_some() {
                output.push(json!({
                    "type": "reasoning", "id": item_id("rs", response_id), "status": item_status,
                    "summary": [{"type": "summary_text", "text": self.reasoning}]
                }));
            }
            if self.message_output_index.is_some() || !self.annotations.is_empty() {
                output.push(json!({
                    "type": "message", "id": item_id("msg", response_id), "role": "assistant", "status": item_status,
                    "content": [{"type": "output_text", "text": self.text, "annotations": self.annotations}]
                }));
            }
            for tool in self.tools.values() {
                output.push(json!({
                    "type": "function_call", "id": tool.item_id, "call_id": tool.call_id,
                    "name": tool.name, "arguments": tool.arguments, "status": item_status
                }));
            }
            resp["output"] = Value::Array(output);
            if let Some(u) = self.usage.as_ref().or_else(|| chunk.get("usage")) {
                resp["usage"] = chat_usage_to_responses(u);
            }
            let event_type = if incomplete_reason.is_some() {
                "response.incomplete"
            } else {
                "response.completed"
            };
            out.push(json!({"type": event_type, "sequence_number": seq(), "response": resp}));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn responses_request_string_input() {
        let body = json!({
            "model": "gpt-5",
            "instructions": "Be brief.",
            "input": "hello",
            "max_output_tokens": 77
        });
        let chat = responses_request_to_chat(&body);
        let msgs = chat["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[0]["content"], "Be brief.");
        assert_eq!(msgs[1]["role"], "user");
        assert_eq!(msgs[1]["content"], "hello");
        assert_eq!(chat["max_tokens"], 77);
    }

    #[test]
    fn responses_request_items_input() {
        let body = json!({
            "model": "gpt-5",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "function_call", "call_id": "c1", "name": "f", "arguments": "{\"a\":1}"},
                {"type": "function_call_output", "call_id": "c1", "output": "ok"}
            ]
        });
        let chat = responses_request_to_chat(&body);
        let msgs = chat["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[1]["tool_calls"][0]["id"], "c1");
        assert_eq!(msgs[2]["role"], "tool");
        assert_eq!(msgs[2]["tool_call_id"], "c1");
        assert_eq!(msgs[2]["content"], "ok");
    }

    #[test]
    fn responses_reasoning_effort_maps_to_chat_and_back() {
        let chat = responses_request_to_chat(&json!({
            "model": "custom-model",
            "reasoning": {"effort": "high"},
            "input": "hello"
        }));
        assert_eq!(chat["reasoning_effort"], "high");

        let responses = chat_request_to_responses(&json!({
            "model": "custom-model",
            "reasoning_effort": "high",
            "messages": [{"role": "user", "content": "hello"}]
        }));
        assert_eq!(responses["reasoning"]["effort"], "high");
    }

    #[test]
    fn responses_params_forward_and_reasoning_single_form() {
        let chat = responses_request_to_chat(&json!({
            "model": "m", "input": "hi",
            "service_tier": "flex", "prompt_cache_key": "k",
            "safety_identifier": "s", "store": true,
            "text": {"verbosity": "low"},
            "reasoning": {"effort": "high", "summary": "auto"}
        }));
        assert_eq!(chat["service_tier"], "flex");
        assert_eq!(chat["prompt_cache_key"], "k");
        assert_eq!(chat["safety_identifier"], "s");
        assert_eq!(chat["store"], true);
        assert_eq!(chat["verbosity"], "low");
        assert_eq!(chat["reasoning_effort"], "high");
        assert!(chat.get("reasoning").is_none(), "{chat}");
    }

    #[test]
    fn chat_annotations_survive_into_responses_output() {
        let resp = chat_response_to_responses(
            &json!({
                "id": "chatcmpl-1", "created": 1, "model": "m",
                "choices": [{"message": {"role": "assistant", "content": "fact",
                    "annotations": [{"type": "url_citation", "url_citation": {
                        "url": "https://example.com", "title": "Ex",
                        "start_index": 0, "end_index": 4}}],
                    "citations": {"citationSources": [{
                        "uri": "https://gemini.example", "startIndex": 0, "endIndex": 4}]}},
                    "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }),
            "m",
        );
        let ann = &resp["output"][0]["content"][0]["annotations"];
        assert_eq!(ann.as_array().unwrap().len(), 2, "{ann}");
        assert_eq!(ann[0]["url_citation"]["url"], "https://example.com");
        assert_eq!(ann[1]["url_citation"]["url"], "https://gemini.example");
    }

    #[test]
    fn responses_json_maps_assistant_text_and_usage() {
        let chat = responses_response_to_chat(
            &json!({
                "id": "resp_1",
                "object": "response",
                "status": "completed",
                "model": "custom-model",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "2"}]}],
                "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}
            }),
            "custom-model",
        );
        assert_eq!(chat["choices"][0]["message"]["content"], "2");
        assert_eq!(chat["choices"][0]["finish_reason"], "stop");
        assert_eq!(chat["usage"]["total_tokens"], 4);
    }

    #[test]
    fn responses_stream_maps_text_to_chat_chunks() {
        let mut stream = ResponsesToOpenaiStream::default();
        let created = crate::sse::SseEvent { event: Some("response.created".into()), data: json!({"type":"response.created","response":{"id":"resp_1","model":"custom-model","created_at":1}}).to_string() };
        let delta = crate::sse::SseEvent {
            event: Some("response.output_text.delta".into()),
            data: json!({"type":"response.output_text.delta","delta":"2"}).to_string(),
        };
        let completed = crate::sse::SseEvent { event: Some("response.completed".into()), data: json!({"type":"response.completed","response":{"id":"resp_1","model":"custom-model","usage":{"input_tokens":3,"output_tokens":1,"total_tokens":4}}}).to_string() };
        let first = stream.translate(&created);
        let text = stream.translate(&delta);
        let last = stream.translate(&completed);
        assert_eq!(first[0]["choices"][0]["delta"]["role"], "assistant");
        assert_eq!(text[0]["choices"][0]["delta"]["content"], "2");
        assert_eq!(last[0]["choices"][0]["finish_reason"], "stop");
        assert_eq!(last[0]["usage"]["total_tokens"], 4);
    }

    #[test]
    fn responses_stream_tool_call_surfaces_call_id() {
        let mut stream = ResponsesToOpenaiStream::default();
        let added = crate::sse::SseEvent {
            event: Some("response.output_item.added".into()),
            data: json!({"type":"response.output_item.added","item":{
                "type":"function_call","id":"fc_1","call_id":"call_1","name":"get_weather","arguments":""
            }}).to_string(),
        };
        let delta = crate::sse::SseEvent {
            event: Some("response.function_call_arguments.delta".into()),
            data: json!({"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"city\":\"Beijing\"}"}).to_string(),
        };
        let completed = crate::sse::SseEvent {
            event: Some("response.completed".into()),
            data: json!({"type":"response.completed","response":{"id":"resp_1","usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}).to_string(),
        };
        let open = stream.translate(&added);
        let args = stream.translate(&delta);
        let last = stream.translate(&completed);
        // the client must echo a `call_id`, not the `fc_…` output-item id
        assert_eq!(
            open[0]["choices"][0]["delta"]["tool_calls"][0]["id"],
            "call_1"
        );
        assert_eq!(
            open[0]["choices"][0]["delta"]["tool_calls"][0]["function"]["name"],
            "get_weather"
        );
        // the delta is keyed by the item id but must land on the same tool index
        assert_eq!(args[0]["choices"][0]["delta"]["tool_calls"][0]["index"], 0);
        assert_eq!(
            args[0]["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
            "{\"city\":\"Beijing\"}"
        );
        assert_eq!(last[0]["choices"][0]["finish_reason"], "tool_calls");
    }

    #[test]
    fn responses_input_file_projects_to_chat_file_part() {
        let chat = responses_request_to_chat(&json!({
            "model": "gpt-5.6-luna",
            "input": [{"type": "message", "role": "user", "content": [{
                "type": "input_file", "filename": "a.pdf", "file_data": "data:application/pdf;base64,JVBERi0="
            }]}]
        }));
        assert_eq!(chat["messages"][0]["content"][0]["type"], "file");
        assert_eq!(
            chat["messages"][0]["content"][0]["file"]["filename"],
            "a.pdf"
        );
    }

    #[test]
    fn chat_tools_survive_conversion_to_responses() {
        let chat = json!({
            "model": "gpt-5.6-luna",
            "messages": [{"role": "user", "content": "weather?"}],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "description": "Get weather",
                    "parameters": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}
                }
            }],
            "tool_choice": {"type": "function", "function": {"name": "get_weather"}},
        });
        let responses = chat_request_to_responses(&chat);
        assert_eq!(responses["tools"][0]["type"], "function");
        assert_eq!(responses["tools"][0]["name"], "get_weather");
        assert!(responses["tools"][0].get("function").is_none());
        assert_eq!(responses["tools"][0]["parameters"]["required"][0], "city");
        assert_eq!(
            responses["tool_choice"],
            json!({"type": "function", "name": "get_weather"})
        );

        // and back again, so an openai-responses hop is lossless for tools
        let round_trip = responses_request_to_chat(&responses);
        assert_eq!(round_trip["tools"][0]["function"]["name"], "get_weather");
    }

    #[test]
    fn flat_tools_shape_converted() {
        let body = json!({
            "model": "gpt-5",
            "input": "x",
            "tools": [{"type": "function", "name": "f", "description": "d", "parameters": {"type": "object"}}]
        });
        let chat = responses_request_to_chat(&body);
        assert_eq!(chat["tools"][0]["type"], "function");
        assert_eq!(chat["tools"][0]["function"]["name"], "f");
        assert_eq!(chat["tools"][0]["function"]["parameters"]["type"], "object");
    }

    #[test]
    fn responses_tool_policy_survives_format_translation() {
        let response_body = json!({
            "model": "gpt-5",
            "input": "run the tool",
            "tools": [],
            "tool_choice": "required",
            "parallel_tool_calls": false,
        });
        let chat = responses_request_to_chat(&response_body);
        assert_eq!(chat["tool_choice"], "required");
        assert_eq!(chat["parallel_tool_calls"], false);

        let responses = chat_request_to_responses(&chat);
        assert_eq!(responses["tool_choice"], "required");
        assert_eq!(responses["parallel_tool_calls"], false);
    }

    #[test]
    fn chat_json_to_responses() {
        let chat = json!({
            "id": "chatcmpl-1", "created": 5, "model": "gpt-5",
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": "hi there"}}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 4, "total_tokens": 7}
        });
        let resp = chat_response_to_responses(&chat, "gpt-5");
        assert_eq!(resp["object"], "response");
        assert_eq!(resp["status"], "completed");
        assert_eq!(resp["output"][0]["content"][0]["text"], "hi there");
        assert_eq!(resp["usage"]["input_tokens"], 3);
        assert_eq!(resp["usage"]["output_tokens"], 4);
    }

    #[test]
    fn responses_stream_events() {
        let mut st = ResponsesStreamState::default();
        let chunk1 = json!({
            "id": "c1", "created": 5, "model": "m",
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": "he"}, "finish_reason": null}]
        });
        let evs = st.translate_chunk(&chunk1, false, "resp_1");
        assert_eq!(evs[0]["type"], "response.created");
        assert_eq!(evs[1]["type"], "response.in_progress");
        assert_eq!(evs[2]["type"], "response.output_item.added");
        assert_eq!(evs[3]["type"], "response.content_part.added");
        assert_eq!(evs[4]["type"], "response.output_text.delta");
        assert_eq!(evs[4]["delta"], "he");

        let chunk2 = json!({
            "id": "c1", "created": 5, "model": "m",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 2, "completion_tokens": 2, "total_tokens": 4}
        });
        let evs = st.translate_chunk(&chunk2, true, "resp_1");
        assert_eq!(evs.last().unwrap()["type"], "response.completed");
        assert_eq!(
            evs.last().unwrap()["response"]["output"][0]["content"][0]["text"],
            "he"
        );
        assert_eq!(evs.last().unwrap()["response"]["usage"]["input_tokens"], 2);
    }

    #[test]
    fn responses_stream_retention_overflow_is_flagged() {
        let mut st = ResponsesStreamState::default();
        st.retained = MAX_STREAM_RETAINED_BYTES - 2;
        let chunk = json!({
            "id": "c1", "created": 5, "model": "m",
            "choices": [{"index": 0, "delta": {"content": "hello"}, "finish_reason": null}]
        });
        st.translate_chunk(&chunk, false, "resp_1");
        assert!(st.overflowed, "past-cap retention is flagged for the pump");
        assert!(st.text.is_empty(), "the over-cap delta is not retained");
    }

    #[test]
    fn responses_stream_events_preserve_tool_calls() {
        let mut st = ResponsesStreamState::default();
        let start = json!({
            "id": "c1", "created": 5, "model": "m",
            "choices": [{"index": 0, "delta": {"role": "assistant"}, "finish_reason": null}]
        });
        let call = json!({
            "id": "c1", "created": 5, "model": "m",
            "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "exec", "arguments": "{\"command\":\"printf ok\"}"}}]}, "finish_reason": null}]
        });
        let start_events = st.translate_chunk(&start, false, "resp_1");
        let call_events = st.translate_chunk(&call, false, "resp_1");
        let done_events = st.translate_chunk(
            &json!({"usage": {"prompt_tokens": 2, "completion_tokens": 2, "total_tokens": 4}}),
            true,
            "resp_1",
        );
        assert_eq!(start_events[0]["type"], "response.created");
        let added = call_events
            .iter()
            .find(|event| event["type"] == "response.output_item.added")
            .unwrap();
        assert_eq!(added["item"]["type"], "function_call");
        assert_eq!(added["item"]["name"], "exec");
        assert!(call_events
            .iter()
            .any(|event| event["type"] == "response.function_call_arguments.delta"));
        assert!(done_events
            .iter()
            .any(|event| event["type"] == "response.output_item.done"
                && event["item"]["type"] == "function_call"));
        let completed = done_events
            .iter()
            .find(|event| event["type"] == "response.completed")
            .unwrap();
        assert_eq!(completed["response"]["output"][0]["type"], "function_call");
    }

    #[test]
    fn responses_stream_length_is_incomplete() {
        let mut st = ResponsesStreamState::default();
        st.translate_chunk(
            &json!({
                "id": "c1", "created": 5, "model": "m",
                "choices": [{"index": 0, "delta": {"content": "partial"}, "finish_reason": null}]
            }),
            false,
            "resp_1",
        );
        let events = st.translate_chunk(
            &json!({
                "id": "c1", "created": 5, "model": "m",
                "choices": [{"index": 0, "delta": {}, "finish_reason": "length"}]
            }),
            true,
            "resp_1",
        );
        let incomplete = events
            .iter()
            .find(|event| event["type"] == "response.incomplete")
            .unwrap();
        assert_eq!(incomplete["response"]["status"], "incomplete");
        assert_eq!(
            incomplete["response"]["incomplete_details"]["reason"],
            "max_output_tokens"
        );
        assert!(!events
            .iter()
            .any(|event| event["type"] == "response.completed"));
    }
}

#[cfg(test)]
mod responses_stream_reasoning_tests {
    use super::ResponsesStreamState;
    use serde_json::json;

    /// The thinking stream was dropped on the Responses **streaming** path:
    /// the non-streaming response carried `output[0].type == "reasoning"`
    /// while the streaming one emitted `output_text` only. A client on this
    /// endpoint (the harness itself) therefore saw a thinking model answer
    /// with no reasoning, on the same model that showed it over
    /// /v1/chat/completions.
    #[test]
    fn the_reasoning_item_is_streamed() {
        let mut st = ResponsesStreamState::default();
        let first = json!({
            "id": "c1", "created": 5, "model": "beam-free",
            "choices": [{"index": 0, "delta": {"reasoning_content": "let me think"}, "finish_reason": null}]
        });
        let evs = st.translate_chunk(&first, false, "resp_1");
        let kinds: Vec<&str> = evs.iter().filter_map(|e| e["type"].as_str()).collect();
        println!("events: {kinds:?}");
        assert!(
            kinds.contains(&"response.output_item.added"),
            "no reasoning item opened: {kinds:?}"
        );
        let opened = evs
            .iter()
            .find(|e| e["type"] == "response.output_item.added")
            .unwrap();
        assert_eq!(
            opened["item"]["type"], "reasoning",
            "opened the wrong item: {opened}"
        );
        let delta = evs
            .iter()
            .find(|e| e["type"] == "response.reasoning_summary_text.delta")
            .expect("the reasoning delta was not emitted");
        assert_eq!(delta["delta"], "let me think");
    }

    #[test]
    fn reasoning_before_text_and_both_survive_finalize() {
        let mut st = ResponsesStreamState::default();
        st.translate_chunk(
            &json!({"id":"c1","created":5,"model":"m","choices":[{"index":0,"delta":{"reasoning_content":"think "},"finish_reason":null}]}),
            false,
            "resp_1",
        );
        st.translate_chunk(
            &json!({"id":"c1","created":5,"model":"m","choices":[{"index":0,"delta":{"reasoning_content":"more"},"finish_reason":null}]}),
            false,
            "resp_1",
        );
        st.translate_chunk(
            &json!({"id":"c1","created":5,"model":"m","choices":[{"index":0,"delta":{"content":"81"},"finish_reason":null}]}),
            false,
            "resp_1",
        );
        let final_evs = st.translate_chunk(
            &json!({"id":"c1","created":5,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}}),
            true,
            "resp_1",
        );
        let completed = final_evs
            .iter()
            .find(|e| e["type"] == "response.completed")
            .expect("no completed event");
        let output = completed["response"]["output"].as_array().unwrap();
        let kinds: Vec<&str> = output.iter().filter_map(|o| o["type"].as_str()).collect();
        println!("final output: {kinds:?}");
        assert_eq!(
            kinds,
            vec!["reasoning", "message"],
            "wrong output mix: {kinds:?}"
        );
        assert_eq!(
            output[0]["summary"][0]["text"], "think more",
            "the reasoning summary is incomplete"
        );
        assert_eq!(output[1]["content"][0]["text"], "81");
        // the reasoning index precedes the message index
        assert_eq!(output[0]["id"], "rs_1");
    }

    /// A model that did not think must not gain an empty reasoning item.
    #[test]
    fn no_thinking_means_no_reasoning_item() {
        let mut st = ResponsesStreamState::default();
        let evs = st.translate_chunk(
            &json!({"id":"c1","created":5,"model":"m","choices":[{"index":0,"delta":{"content":"hi"},"finish_reason":"stop"}]}),
            true,
            "resp_1",
        );
        let kinds: Vec<&str> = evs.iter().filter_map(|e| e["type"].as_str()).collect();
        assert!(
            !kinds.iter().any(|k| k.contains("reasoning")),
            "an empty reasoning item appeared: {kinds:?}"
        );
        let completed = evs
            .iter()
            .find(|e| e["type"] == "response.completed")
            .unwrap();
        let output = completed["response"]["output"].as_array().unwrap();
        assert_eq!(output.len(), 1, "unexpected extra output item: {output:?}");
        assert_eq!(output[0]["type"], "message");
    }
}

#[cfg(test)]
mod api_compat_edge_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn response_format_roundtrips_through_text_format() {
        let schema = json!({"type": "object", "properties": {"x": {"type": "string"}}});
        let resp = chat_request_to_responses(&json!({
            "model": "gpt-5",
            "messages": [{"role": "user", "content": "hi"}],
            "response_format": {"type": "json_schema", "json_schema": {
                "name": "r", "schema": schema, "strict": true
            }}
        }));
        assert_eq!(resp["text"]["format"]["type"], "json_schema");
        assert_eq!(resp["text"]["format"]["name"], "r");
        assert_eq!(resp["text"]["format"]["strict"], true);
        assert_eq!(resp["text"]["format"]["schema"]["type"], "object");

        let chat = responses_request_to_chat(&json!({
            "model": "gpt-5", "input": "hi",
            "text": {"format": {"type": "json_object"}}
        }));
        assert_eq!(chat["response_format"], json!({"type": "json_object"}));
    }

    #[test]
    fn roxy1_responses_identity_sequence_created() {
        let chat = json!({"id": "chatcmpl-abc", "model": "m",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}});
        let a = chat_response_to_responses(&chat, "m");
        let b = chat_response_to_responses(&json!({"model": "m",
            "choices": [{"message": {"content": "x"}}]}), "m");
        assert!(a["id"].as_str().unwrap().starts_with("resp_"));
        assert_ne!(a["id"], b["id"]);
        assert!(a["created_at"].as_i64().unwrap() > 0);

        let mut st = ResponsesStreamState::default();
        let chunk = json!({"model": "m", "created": 1700000000,
            "choices": [{"index": 0, "delta": {"content": "hi"}, "finish_reason": null}]});
        let events = st.translate_chunk(&chunk, false, "resp_test");
        assert_eq!(events[0]["type"], "response.created");
        assert_eq!(events[0]["sequence_number"], 0);
        assert_eq!(events[1]["sequence_number"], 1);
        assert_eq!(events[0]["response"]["created_at"], 1700000000);
        assert!(events[0]["response"].get("sequence_number").is_none());
        let done = st.translate_chunk(
            &json!({"model": "m", "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
            true, "resp_test");
        let last = done.last().unwrap();
        assert_eq!(last["response"]["created_at"], 1700000000);
    }

    #[test]
    fn roxy1_flat_tool_choice_both_ways() {
        let chat = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "function", "function": {"name": "a", "parameters": {}}}],
            "tool_choice": {"type": "function", "name": "a"}});
        let resp = chat_request_to_responses(&chat);
        assert_eq!(resp["tool_choice"]["name"], "a");
        let back = responses_request_to_chat(&json!({"model": "m", "input": "hi",
            "tools": [{"type": "function", "name": "a", "parameters": {}}],
            "tool_choice": {"type": "function", "name": "a"}}));
        assert_eq!(back["tool_choice"]["function"]["name"], "a");
    }

}

#[cfg(test)]
mod roxy3_tests {
    use super::*;
    #[test]
    fn response_and_item_ids_are_unique_per_conversion() {
        let chat = serde_json::json!({
            "id": "chatcmpl-same",
            "choices": [{"message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1}
        });
        let a = chat_response_to_responses(&chat, "m");
        let b = chat_response_to_responses(&chat, "m");
        assert_ne!(a["id"], b["id"]);
        assert_ne!(a["output"][0]["id"], b["output"][0]["id"]);
        assert_ne!(a["output"][0]["id"], "msg_0");
    }
}
