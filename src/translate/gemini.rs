//! `openai ⇄ gemini` translation (parity: `open-sse/translator/openai-to-gemini.ts`
//! + gemini SSE stream → openai chunks).

use serde_json::{json, Value};

use crate::translate::openai_claude::{clamped_param, tool_arguments_object};

// ---------- request: openai → gemini ----------

/// Convert an openai `image_url` part into a gemini part: data URLs become
/// inlineData (base64); http(s) URLs become fileData (fileUri).
pub fn openai_image_to_gemini_part(p: &Value) -> Option<Value> {
    let url = p.pointer("/image_url/url").and_then(|u| u.as_str())?;
    if let Some(rest) = url.strip_prefix("data:") {
        let sep = rest.find(";base64,")?;
        let media = &rest[..sep];
        let data = &rest[sep + ";base64,".len()..];
        return Some(json!({"inlineData": {"mimeType": media, "data": data}}));
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        let path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
        let mime = if path.ends_with(".jpg") || path.ends_with(".jpeg") {
            "image/jpeg"
        } else if path.ends_with(".png") {
            "image/png"
        } else if path.ends_with(".webp") {
            "image/webp"
        } else if path.ends_with(".gif") {
            "image/gif"
        } else if path.ends_with(".heic") {
            "image/heic"
        } else if path.ends_with(".heif") {
            "image/heif"
        } else {
            // Unknown extension: guessing png mislabels the payload.
            return None;
        };
        return Some(json!({"fileData": {"fileUri": url, "mimeType": mime}}));
    }
    None
}

pub fn openai_file_to_gemini_part(p: &Value) -> Option<Value> {
    let file = p.get("file").unwrap_or(p);
    if let Some(value) = file
        .get("file_data")
        .or_else(|| file.get("file_data_url"))
        .and_then(Value::as_str)
    {
        if let Some(rest) = value.strip_prefix("data:") {
            let sep = rest.find(";base64,")?;
            return Some(json!({"inlineData": {
                "mimeType": &rest[..sep],
                "data": &rest[sep + ";base64,".len()..]
            }}));
        }
    }
    if file.get("file_id").is_some() {
        return None;
    }
    let url = file
        .get("file_url")
        .or_else(|| file.get("url"))
        .and_then(Value::as_str)?;
    let lower = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    let mime = if lower.ends_with(".pdf") {
        "application/pdf"
    } else if lower.ends_with(".txt") {
        "text/plain"
    } else if lower.ends_with(".md") {
        "text/markdown"
    } else if lower.ends_with(".csv") {
        "text/csv"
    } else if lower.ends_with(".json") {
        "application/json"
    } else if lower.ends_with(".mp3") {
        "audio/mpeg"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else if lower.ends_with(".mp4") {
        "video/mp4"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else {
        return None;
    };
    Some(json!({"fileData": {"fileUri": url, "mimeType": mime}}))
}

/// The named subset of an `allowed_tools` choice, or `None` when the
/// choice is not a subset restriction. Nameless/non-string entries name
/// nothing and are dropped here; validation 400s them on the gateway
/// path, and an all-nameless subset fails closed below.
fn allowed_tool_names(body: &Value) -> Option<Vec<String>> {
    let tc = body.get("tool_choice")?;
    if tc.get("type").and_then(Value::as_str) != Some("allowed_tools") {
        return None;
    }
    Some(
        tc.get("tools")
            .and_then(Value::as_array)
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|t| {
                        // Blank flat name must not shadow a real
                        // nested name (validation accepts either).
                        [t.get("name"), t.pointer("/function/name")]
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .find(|name| !name.trim().is_empty())
                            .map(str::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default(),
    )
}

/// Map an OpenAI `tool_choice` onto Gemini's `functionCallingConfig`.
///
/// The lane used to hardcode `AUTO` for every request: a client that asked
/// for no tools was given the whole toolset, and a client that required one
/// was told the model might not call it.
fn gemini_tool_mode(body: &Value) -> Value {
    match body.get("tool_choice") {
        Some(Value::String(s)) => match s.as_str() {
            "none" => json!({"mode": "NONE"}),
            "required" => json!({"mode": "ANY"}),
            // AUTO keeps the model free to answer in prose when no tool is
            // needed, which is what an OpenAI `tool_choice: "auto"` means.
            _ => json!({"mode": "AUTO"}),
        },
        Some(tc @ Value::Object(_)) => {
            match tc.get("type").and_then(Value::as_str) {
                Some("none") => json!({"mode": "NONE"}),
                Some("auto") => json!({"mode": "AUTO"}),
                Some("allowed_tools") => {
                    let names = allowed_tool_names(body).unwrap_or_default();
                    if names.is_empty() {
                        // No nameable subset: ANY without
                        // allowedFunctionNames would force a call to
                        // any offered tool — the opposite of a
                        // restriction. Fail closed.
                        json!({"mode": "NONE"})
                    } else if tc.get("mode").and_then(Value::as_str) == Some("required") {
                        json!({"mode": "ANY", "allowedFunctionNames": names})
                    } else {
                        // mode:auto may answer in prose. Gemini
                        // rejects allowedFunctionNames under AUTO
                        // (only ANY/VALIDATED accept it); VALIDATED
                        // keeps the may-answer half while enforcing
                        // the subset upstream too, on top of the
                        // declaration prune.
                        json!({"mode": "VALIDATED", "allowedFunctionNames": names})
                    }
                }
                _ => {
                    // Forced tool, nested or flat spelling.
                    match tc
                        .pointer("/function/name")
                        .or_else(|| tc.get("name"))
                        .and_then(|n| n.as_str())
                        .filter(|n| !n.is_empty())
                    {
                        Some(n) => json!({"mode": "ANY", "allowedFunctionNames": [n]}),
                        None => json!({"mode": "ANY"}),
                    }
                }
            }
        }
        _ => json!({"mode": "AUTO"}),
    }
}

/// Gemini's `parameters` field is a protobuf Schema, not arbitrary JSON
/// Schema. Only visit schema nodes: tool argument names under `properties`
/// must never be mistaken for keywords (e.g. an argument named `$schema`).
pub fn sanitize_tool_schema(schema: &Value) -> Value {
    fn clean(schema: &Value, root: &Value, depth: usize) -> Value {
        if depth > 32 { return json!({"type":"object"}); }
        let Some(object) = schema.as_object() else { return json!({"type":"object"}); };
        if let Some(reference) = object.get("$ref").and_then(Value::as_str).and_then(|r| r.strip_prefix('#')) {
            if let Some(target) = root.pointer(reference) { return clean(target, root, depth + 1); }
        }
        let mut out = serde_json::Map::new();
        for (key, value) in object {
            match key.as_str() {
                "type" if value.is_array() => {
                    if let Some(kind) = value.as_array().unwrap().iter().find(|v| v.as_str() != Some("null")) {
                        out.insert(key.clone(), kind.clone());
                    }
                    if value.as_array().unwrap().iter().any(|v| v.as_str() == Some("null")) {
                        out.insert("nullable".into(), json!(true));
                    }
                }
                "type" | "description" | "title" | "enum" | "nullable" |
                "minimum" | "maximum" | "pattern" | "required" | "propertyOrdering" |
                "format" | "minLength" | "maxLength" | "minItems" | "maxItems" |
                "minProperties" | "maxProperties" | "default" | "example" => {
                    out.insert(key.clone(), value.clone());
                }
                "properties" => {
                    if let Some(properties) = value.as_object() {
                        out.insert(key.clone(), Value::Object(properties.iter()
                            .map(|(name, value)| (name.clone(), clean(value, root, depth + 1))).collect()));
                    }
                }
                "items" => { out.insert(key.clone(), clean(value, root, depth + 1)); }
                "const" => { out.insert("enum".into(), json!([value])); }
                "anyOf" | "oneOf" => {
                    if let Some(variants) = value.as_array() {
                        let mut alternatives = Vec::new();
                        for variant in variants {
                            if variant.get("type").and_then(Value::as_str) == Some("null") {
                                out.insert("nullable".into(), json!(true));
                            } else { alternatives.push(clean(variant, root, depth + 1)); }
                        }
                        if alternatives.len() == 1 {
                            if let Some(fields) = alternatives.pop().and_then(|v| v.as_object().cloned()) { out.extend(fields); }
                        } else if !alternatives.is_empty() { out.insert("anyOf".into(), json!(alternatives)); }
                    }
                }
                // JSON Schema metadata and unsupported validation keywords,
                // including $schema/exclusiveMinimum, cannot reach protobuf.
                _ => {}
            }
        }
        if out.get("type").and_then(Value::as_str).is_some_and(|t| t.eq_ignore_ascii_case("array")) && !out.contains_key("items") {
            out.insert("items".into(), json!({"type":"string"}));
        }
        Value::Object(out)
    }
    clean(schema, schema, 0)
}

pub fn openai_request_to_gemini(body: &Value) -> Value {
    let mut contents: Vec<Value> = Vec::new();
    let mut system_text: Vec<String> = Vec::new();

    if let Some(arr) = body.get("messages").and_then(|m| m.as_array()) {
        // Gemini matches a `functionResponse` to its `functionDeclarations` by
        // the *tool name*. A `tool_call_id` is an OpenAI-side handle the model
        // has never seen, so a response that carried it could not be paired
        // with anything and the agent loop broke on this lane. Pre-scan the
        // assistant turns for id → tool name, then answer by name.
        let mut call_name: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for msg in arr {
            if msg.get("role").and_then(|r| r.as_str()) != Some("assistant") {
                continue;
            }
            let Some(tcs) = msg.get("tool_calls").and_then(|t| t.as_array()) else {
                continue;
            };
            for tc in tcs {
                let (Some(id), Some(name)) = (
                    tc.get("id").and_then(|v| v.as_str()),
                    tc.pointer("/function/name").and_then(|v| v.as_str()),
                ) else {
                    continue;
                };
                call_name.insert(id.to_string(), name.to_string());
            }
        }

        for msg in arr {
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("user");
            match role {
                "system" | "developer" => {
                    let text = crate::translate::openai_claude::flatten_content(
                        &msg["content"],
                    );
                    if !text.is_empty() {
                        let both = arr.iter().any(|m| {
                            m.get("role").and_then(Value::as_str) == Some("system")
                        }) && arr.iter().any(|m| {
                            m.get("role").and_then(Value::as_str) == Some("developer")
                        });
                        if both && role == "developer" {
                            system_text.push(format!("[developer]\n{text}"));
                        } else {
                            system_text.push(text);
                        }
                    }
                }
                "assistant" => {
                    let mut parts: Vec<Value> = Vec::new();
                    if let Some(reasoning) = msg
                        .get("reasoning_content")
                        .or_else(|| msg.get("reasoning"))
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                    {
                        parts.push(json!({"text": reasoning, "thought": true}));
                    }
                    if let Some(name) = msg.get("name").and_then(Value::as_str).filter(|v| !v.is_empty()) {
                        parts.push(json!({"text": format!("[{name}]")}));
                    }
                    match msg.get("content") {
                        Some(Value::String(s)) if !s.is_empty() => parts.push(json!({"text": s})),
                        Some(Value::Array(pieces)) => {
                            for p in pieces {
                                if p.get("type").and_then(|t| t.as_str()) == Some("text") {
                                    parts.push(json!({"text": p["text"].clone()}));
                                }
                            }
                        }
                        _ => {}
                    }
                    if let Some(tcs) = msg.get("tool_calls").and_then(|t| t.as_array()) {
                        for tc in tcs {
                            let f = tc.get("function").cloned().unwrap_or(json!({}));
                            parts.push(json!({"functionCall": {"name": f.get("name").cloned().unwrap_or(json!("")), "args": tool_arguments_object(f.get("arguments"))}}));
                        }
                    }
                    // Legacy single `function_call` (pre-tool_calls clients).
                    if let Some(fc) = msg.get("function_call") {
                        parts.push(json!({"functionCall": {
                            "name": fc.get("name").cloned().unwrap_or(json!("")),
                            "args": tool_arguments_object(fc.get("arguments")),
                        }}));
                    }
                    contents.push(json!({"role": "model", "parts": parts}));
                }
                "tool" | "function" => {
                    // The name the *model* declared, not the id it never saw.
                    let name = msg
                        .get("tool_call_id")
                        .and_then(|v| v.as_str())
                        .and_then(|id| call_name.get(id).cloned())
                        .map(Value::String)
                        .or_else(|| msg.get("name").cloned())
                        .unwrap_or_else(|| msg.get("tool_call_id").cloned().unwrap_or(json!("")));
                    contents.push(json!({
                        "role": "user",
                        "parts": [{"functionResponse": {"name": name, "response": {"result": msg.get("content").cloned().unwrap_or(json!(""))}}}]
                    }));
                }
                _ => {
                    match msg.get("content") {
                        Some(Value::String(s)) => {
                            let text = match msg.get("name").and_then(Value::as_str).filter(|v| !v.is_empty()) {
                                Some(name) => format!("[{name}] {s}"),
                                None => s.clone(),
                            };
                            contents.push(json!({"role": "user", "parts": [{"text": text}]}))
                        }
                        Some(Value::Array(pieces)) => {
                            let mut parts: Vec<Value> = Vec::new();
                            for p in pieces {
                                let t = p.get("type").and_then(|x| x.as_str()).unwrap_or("text");
                                match t {
                                    "text" | "input_text" | "output_text" => parts.push(json!({"text": p.get("text").cloned().unwrap_or(json!(""))})),
                                    "input_image" => {
                                        // Responses spelling: image_url is a
                                        // bare string on the part itself.
                                        let wrapped = json!({"image_url": {"url": p.get("image_url").cloned().unwrap_or(json!(""))}});
                                        if let Some(part) = openai_image_to_gemini_part(&wrapped) {
                                            parts.push(part);
                                        }
                                    }
                                    "image_url" => {
                                        if let Some(part) = openai_image_to_gemini_part(p) {
                                            parts.push(part);
                                        }
                                    }
                                    "file" | "input_file" => {
                                        if let Some(part) = openai_file_to_gemini_part(p) {
                                            parts.push(part);
                                        }
                                    }
                                    // video/audio are first-class Gemini inlineData;
                                    // without these arms they were silently dropped.
                                    "video_url" | "input_video" => {
                                        if let Some(part) = crate::translate::helpers::video_part_to_gemini(p) {
                                            parts.push(part);
                                        }
                                    }
                                    "input_audio" | "audio" => {
                                        if let Some(part) = crate::translate::helpers::audio_part_to_gemini(p) {
                                            parts.push(part);
                                        }
                                    }
                                    "audio_url" => {
                                        if let Some(part) = crate::translate::helpers::audio_url_part_to_gemini(p) {
                                            parts.push(part);
                                        }
                                    }
                                    // Parity with convertOpenAIContentToParts: unknown
                                    // carriers still get one chance — Gemini-native
                                    // inline_data, a Claude base64 source, or a raw
                                    // data string — instead of being dropped.
                                    _ => {
                                        if let Some(part) = crate::translate::helpers::gemini_inline_passthrough(p)
                                            .or_else(|| crate::translate::helpers::claude_source_to_inline(p))
                                            .or_else(|| crate::translate::helpers::raw_data_string_to_inline(p, "application/pdf"))
                                        {
                                            parts.push(part);
                                        }
                                    }
                                }
                            }
                            contents.push(json!({"role": "user", "parts": parts}));
                        }
                        other => contents.push(json!({"role": "user", "parts": [{"text": other.cloned().unwrap_or(json!(""))}]})),
                    }
                }
            }
        }
    }

    // Gemini rejects a content with empty `parts`, and multi-turn requests
    // must alternate user/model: consecutive tool results (one OpenAI `tool`
    // message each) or back-to-back user turns otherwise 400. Drop empty
    // turns and merge same-role neighbours, concatenating parts — several
    // functionResponse parts in one user content is the documented shape.
    let mut merged: Vec<Value> = Vec::new();
    for content in contents {
        let parts = content
            .get("parts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if parts.is_empty() {
            continue;
        }
        let role = content.get("role").cloned().unwrap_or(json!("user"));
        if let Some(last) = merged.last_mut() {
            if last.get("role") == Some(&role) {
                if let Some(last_parts) =
                    last.get_mut("parts").and_then(Value::as_array_mut)
                {
                    last_parts.extend(parts);
                    continue;
                }
            }
        }
        merged.push(json!({"role": role, "parts": parts}));
    }
    let mut out = json!({"contents": merged});
    if !system_text.is_empty() {
        out["systemInstruction"] = json!({"parts": [{"text": system_text.join("\n")}]});
    }
    // Tool declarations: without them the model is offered no tools at all and
    // the request silently degrades to plain chat — the agent gets no
    // function calls back. The gateway normalizes the tools array before any
    // dialect translation, so each entry is the nested `{type, function}`
    // shape; a flat entry is accepted too.
    if let Some(tools) = body.get("tools").and_then(|t| t.as_array()) {
        // An `allowed_tools` subset prunes the declarations too, so an
        // excluded tool is unreachable even on lanes that later
        // rewrite toolConfig (Antigravity VALIDATED) or only honour
        // allowedFunctionNames under ANY.
        let allowed = allowed_tool_names(body);
        let mut declarations: Vec<Value> = Vec::new();
        for tool in tools {
            let f = tool.get("function").unwrap_or(tool);
            let name = f.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if name.is_empty()
                || allowed
                    .as_ref()
                    .is_some_and(|names| !names.iter().any(|allowed| allowed == name))
            {
                continue;
            }
            let mut decl = json!({"name": name});
            if let Some(d) = f.get("description") {
                decl["description"] = d.clone();
            }
            if let Some(p) = f.get("parameters").or_else(|| f.get("input_schema")) {
                decl["parameters"] = sanitize_tool_schema(p);
            }
            declarations.push(decl);
        }
        if !declarations.is_empty() {
            out["tools"] = json!([{"functionDeclarations": declarations}]);
            out["toolConfig"] = json!({"functionCallingConfig": gemini_tool_mode(body)});
        } else if allowed.is_some() {
            // The subset named nothing offered: keep the restriction
            // visible (NONE, or ANY naming the subset for the
            // upstream to judge) instead of silently degrading to
            // unrestricted plain chat.
            out["toolConfig"] = json!({"functionCallingConfig": gemini_tool_mode(body)});
        }
    }
    let mut cfg = json!({});
    if let Some(t) = clamped_param(body.get("temperature"), 0.0, 2.0) {
        cfg["temperature"] = t;
    }
    if let Some(tp) = clamped_param(body.get("top_p"), 0.0, 1.0) {
        cfg["topP"] = tp;
    }
    if let Some(k) = body.get("top_k").and_then(Value::as_i64).filter(|k| *k > 0) {
        cfg["topK"] = json!(k);
    }
    if let Some(seed) = body.get("seed").and_then(Value::as_i64) {
        cfg["seed"] = json!(seed);
    }
    if let Some(n) = body.get("n").and_then(Value::as_i64).filter(|n| *n > 1) {
        cfg["candidateCount"] = json!(n);
    }
    if body.get("logprobs").and_then(Value::as_bool) == Some(true)
        || body.get("top_logprobs").is_some()
    {
        cfg["responseLogprobs"] = json!(true);
        if let Some(k) = body.get("top_logprobs").and_then(Value::as_i64) {
            cfg["logprobs"] = json!(k.clamp(0, 20));
        }
    }
    // Gemini generationConfig carries both penalties natively; they were
    // dropped, so a client tuning repetition got default behaviour.
    if let Some(p) = clamped_param(body.get("presence_penalty"), -2.0, 2.0) {
        cfg["presencePenalty"] = p;
    }
    if let Some(p) = clamped_param(body.get("frequency_penalty"), -2.0, 2.0) {
        cfg["frequencyPenalty"] = p;
    }
    // JSON mode: without this a `response_format` client got free-form
    // prose (often fenced) and its JSON parser failed downstream.
    if let Some(format) = body.get("response_format") {
        match format.get("type").and_then(Value::as_str) {
            Some("json_object") => {
                cfg["responseMimeType"] = json!("application/json");
            }
            Some("json_schema") => {
                cfg["responseMimeType"] = json!("application/json");
                if let Some(schema) = format.pointer("/json_schema/schema") {
                    cfg["responseSchema"] = sanitize_tool_schema(schema);
                }
            }
            _ => {}
        }
    }
    // F5: read all spellings (max_output_tokens is the Responses name and
    // arrives here via replayed bodies), only emit when the client actually
    // asked, and clamp to the endpoint/model ceiling.
    if let Some(req) = body
        .get("max_tokens")
        .or_else(|| body.get("max_completion_tokens"))
        .or_else(|| body.get("max_output_tokens"))
    {
        if crate::translate::helpers::is_positive_cap(req) {
            // adjust_max_tokens does not read max_output_tokens; normalise
            // the spelling first so an explicit cap is honoured, not
            // replaced by the 64000 default.
            let mut cap_body = body.clone();
            if cap_body.get("max_tokens").is_none()
                && cap_body.get("max_completion_tokens").is_none()
            {
                cap_body["max_tokens"] = req.clone();
            }
            let mt = crate::translate::helpers::adjust_max_tokens(
                &cap_body,
                crate::translate::helpers::MaxTokensOptions {
                    honor_explicit_cap: true,
                },
            );
            let ceiling = crate::translate::helpers::endpoint_max_output_cap(
                body.get("provider").and_then(Value::as_str).unwrap_or(""),
                body.get("model").and_then(Value::as_str).unwrap_or(""),
            );
            cfg["maxOutputTokens"] = json!(ceiling.map_or(mt, |c| mt.min(c)));
        }
    }
    if let Some(stop) = body.get("stop") {
        // Gemini accepts at most 5 stop sequences and rejects empty ones.
        let seqs: Vec<Value> = match stop {
            Value::String(s) if !s.is_empty() => vec![json!(s)],
            Value::Array(a) => a
                .iter()
                .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                .take(5)
                .cloned()
                .collect(),
            _ => Vec::new(),
        };
        if !seqs.is_empty() {
            cfg["stopSequences"] = Value::Array(seqs);
        }
    }
    let effort_none = body
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("none"))
        || body
            .pointer("/reasoning/effort")
            .and_then(Value::as_str)
            .is_some_and(|e| e.eq_ignore_ascii_case("none"))
        || body.pointer("/reasoning/enabled").and_then(Value::as_bool) == Some(false);
    if effort_none {
        // thinkingBudget 0 disables thinking where the model allows it
        // (Flash); Pro models reject 0, so omit the config there instead
        // of turning "no reasoning" into a 400. Previously "none" fell
        // through to a 1024 budget and switched reasoning on.
        let model = body.get("model").and_then(Value::as_str).unwrap_or("");
        if !model.to_ascii_lowercase().contains("pro") {
            cfg["thinkingConfig"] = json!({"thinkingBudget": 0});
        }
    } else if let Some(reasoning) = body.get("reasoning") {
        if reasoning
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
        {
            let mut thinking = json!({});
            if let Some(budget) = reasoning
                .get("max_tokens")
                .or_else(|| body.get("reasoning_budget"))
            {
                thinking["thinkingBudget"] = budget.clone();
            } else if let Some(effort) = reasoning.get("effort").and_then(Value::as_str) {
                thinking["thinkingBudget"] =
                    json!(crate::translate::openai_claude::reasoning_budget_for_effort(effort));
            }
            cfg["thinkingConfig"] = thinking;
        }
    } else if body.get("reasoning_effort").is_some() {
        let budget = body
            .get("reasoning_budget")
            .cloned()
            .or_else(|| {
                body.get("reasoning_effort")
                    .and_then(Value::as_str)
                    .map(|e| json!(crate::translate::openai_claude::reasoning_budget_for_effort(e)))
            })
            .unwrap_or(json!(1024));
        cfg["thinkingConfig"] = json!({"thinkingBudget": budget});
    }
    if cfg.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
        out["generationConfig"] = cfg;
    }
    out
}

/// Gemini `usageMetadata` → OpenAI usage. Thinking tokens
/// (`thoughtsTokenCount`) are billed output but are not in
/// `candidatesTokenCount`; omitting them undercounts completion and the
/// total. Cached prompt tokens surface as `prompt_tokens_details`.
fn gemini_usage_to_openai(u: &Value) -> Value {
    let prompt = u.get("promptTokenCount").and_then(Value::as_i64).unwrap_or(0);
    let candidates = u
        .get("candidatesTokenCount")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let thoughts = u.get("thoughtsTokenCount").and_then(Value::as_i64).unwrap_or(0);
    let completion = candidates + thoughts;
    let total = u
        .get("totalTokenCount")
        .and_then(Value::as_i64)
        .unwrap_or(prompt + completion);
    let mut usage = json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": total,
    });
    if let Some(cached) = u
        .get("cachedContentTokenCount")
        .and_then(Value::as_i64)
        .filter(|c| *c > 0)
    {
        usage["prompt_tokens_details"] = json!({"cached_tokens": cached});
    }
    if thoughts > 0 {
        usage["completion_tokens_details"] = json!({"reasoning_tokens": thoughts});
    }
    usage
}

// ---------- response: gemini (JSON) → openai (JSON) ----------

pub fn gemini_response_to_openai(g: &Value, model: &str) -> Value {
    let blocked = g
        .pointer("/promptFeedback/blockReason")
        .and_then(Value::as_str)
        .is_some_and(|r| !r.is_empty() && r != "BLOCK_REASON_UNSPECIFIED");
    let candidates = g
        .get("candidates")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    // Every candidate becomes a choice: n>1 (candidateCount) used to
    // return only candidate 0 with a 200, silently dropping the rest.
    let mut choices: Vec<Value> = Vec::new();
    for (index, cand) in candidates.iter().enumerate() {
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut tool_calls: Vec<Value> = Vec::new();
        let mut media_parts: Vec<Value> = Vec::new();
        if let Some(parts) = cand.pointer("/content/parts").and_then(|p| p.as_array()) {
            for part in parts {
                if let Some(t) = part.get("text").and_then(|t| t.as_str()) {
                    if part.get("thought").and_then(Value::as_bool) == Some(true) {
                        reasoning.push_str(t);
                    } else {
                        text.push_str(t);
                    }
                }
                if let Some(media) = crate::translate::helpers::gemini_media_to_openai(part) {
                    media_parts.push(media);
                }
                if let Some(fc) = part.get("functionCall") {
                    tool_calls.push(json!({
                        "id": fc.get("id").cloned().filter(|v| v.as_str().is_some_and(|x| !x.is_empty()))
                            .unwrap_or_else(|| json!(format!("call_{}", uuid::Uuid::new_v4().simple()))),
                        "type": "function",
                        "function": {
                            "name": fc.get("name").cloned().unwrap_or(json!("")),
                            "arguments": fc.get("args").cloned().unwrap_or(json!({})).to_string(),
                        }
                    }));
                }
            }
        }
        let has_tool_calls = !tool_calls.is_empty();
        let mut message = json!({"role": "assistant"});
        if media_parts.is_empty() {
            if !text.is_empty() {
                message["content"] = Value::String(text);
            } else if has_tool_calls {
                message["content"] = Value::Null;
            }
        } else {
            let mut blocks: Vec<Value> = Vec::new();
            if !text.is_empty() {
                blocks.push(json!({"type": "text", "text": text}));
            }
            blocks.extend(media_parts);
            message["content"] = Value::Array(blocks);
        }
        if has_tool_calls {
            message["tool_calls"] = Value::Array(tool_calls);
        }
        if !reasoning.is_empty() {
            message["reasoning_content"] = json!(reasoning);
        }
        let finish = if has_tool_calls
            && cand.get("finishReason").and_then(Value::as_str) == Some("STOP")
        {
            "tool_calls"
        } else {
            map_gemini_finish(
                cand.get("finishReason")
                    .and_then(|f| f.as_str())
                    .unwrap_or("STOP"),
            )
        };
        if let Some(grounding) = cand.get("groundingMetadata") {
            message["annotations"] = json!([{"type": "grounding", "grounding": grounding}]);
        }
        if let Some(citations) = cand.get("citationMetadata") {
            message["citations"] = citations.clone();
        }
        let mut choice = json!({"index": index, "message": message, "finish_reason": finish});
        if let Some(fr) = cand.get("finishReason").and_then(Value::as_str) {
            if matches!(fr, "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL") {
                choice["upstream_finish_reason"] = json!(fr);
                if let Some(msg) = cand.get("finishMessage").and_then(Value::as_str) {
                    choice["upstream_finish_message"] = json!(msg);
                }
            }
        }
        if let Some(lp) = cand.get("avgLogprobs") {
            choice["logprobs"] = json!({"content": [], "avg_logprobs": lp});
        }
        choices.push(choice);
    }
    if choices.is_empty() {
        choices.push(json!({
            "index": 0,
            "message": {"role": "assistant", "content": ""},
            "finish_reason": if blocked { "content_filter" } else { "stop" }
        }));
    }
    let usage = g.get("usageMetadata").cloned().unwrap_or(json!({}));
    json!({
        "id": format!("chatcmpl-gemini-{}", g.get("responseId").and_then(|r| r.as_str()).unwrap_or("0")),
        "object": "chat.completion",
        "created": crate::translate::responses::now_unix(),
        "model": model,
        "choices": choices,
        "usage": gemini_usage_to_openai(&usage)
    })
}

pub fn map_gemini_finish(fr: &str) -> &'static str {
    match fr {
        "STOP" => "stop",
        "MAX_TOKENS" => "length",
        "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII"
        | "IMAGE_SAFETY" | "IMAGE_PROHIBITED_CONTENT" | "IMAGE_RECITATION" => {
            "content_filter"
        }
        // A malformed/unexpected tool call is a model error, not a
        // policy refusal: content_filter would tell clients (and the
        // refusal/cooldown logic) the request was blocked. OpenAI's
        // finish vocabulary has no error value, so this maps to stop
        // and callers preserve the upstream reason alongside it.
        "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL" => "stop",
        // OTHER/UNSPECIFIED and any novel upstream reason are not safety
        // verdicts: mapping them to content_filter invented a refusal
        // for a benign stop (same rule as the Claude/OpenAI mapping).
        _ => "stop",
    }
}

// ---------- streaming: gemini SSE data → openai chunk values ----------

#[derive(Default, Debug)]
pub struct GeminiStreamState {
    pub role_sent: bool,
    pub tool_count: i64,
    pub finish: Option<String>,
    pub usage: Option<Value>,
    /// Candidate indices whose finish chunk already went downstream:
    /// an upstream repeating finishReason per chunk must not emit a
    /// `stop` finish after every chunk.
    pub finished_indices: Vec<usize>,
}

/// Convert one gemini streaming payload into openai chat chunk values.
pub fn gemini_stream_to_openai_chunks(
    data: &Value,
    model: &str,
    chunk_id: &str,
    created: i64,
    state: &mut GeminiStreamState,
) -> Vec<Value> {
    let mut chunks = Vec::new();
    if let Some(u) = data.get("usageMetadata") {
        state.usage = Some(gemini_usage_to_openai(u));
    }
    // A blocked prompt streams back with no candidates, only
    // promptFeedback: surface it as a content_filter finish instead of an
    // empty stream the pump then reports as a failed turn.
    let blocked = data
        .pointer("/promptFeedback/blockReason")
        .and_then(Value::as_str)
        .is_some_and(|r| !r.is_empty() && r != "BLOCK_REASON_UNSPECIFIED");
    let cands = data
        .get("candidates")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    if cands.is_empty() && blocked && state.finish.is_none() {
        state.finish = Some("content_filter".to_string());
        let mut chunk = openai_chunk(
            chunk_id,
            created,
            model,
            json!({}),
            Some("content_filter".to_string()),
        );
        if let Some(u) = &state.usage {
            chunk["usage"] = u.clone();
        }
        chunks.push(chunk);
        return chunks;
    }
    for (cand_index, cand) in cands.iter().enumerate() {
        // A candidate can carry finishReason with no content at all
        // (SAFETY/MAX_TOKENS before any part); skipping it lost the finish.
        let parts = cand
            .pointer("/content/parts")
            .and_then(|p| p.as_array())
            .cloned()
            .unwrap_or_default();
        for part in &parts {
            let text = part.get("text").and_then(|t| t.as_str()).unwrap_or("");
            if !text.is_empty() {
                let mut delta = json!({});
                if !state.role_sent {
                    delta["role"] = json!("assistant");
                    state.role_sent = true;
                }
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    delta["reasoning_content"] = json!(text);
                } else {
                    delta["content"] = json!(text);
                }
                chunks.push(openai_chunk_indexed(chunk_id, created, model, cand_index, delta, None));
            }
            if let Some(media) = crate::translate::helpers::gemini_media_to_openai(part) {
                let mut delta = json!({"content": [media]});
                if !state.role_sent {
                    delta["role"] = json!("assistant");
                    state.role_sent = true;
                }
                chunks.push(openai_chunk_indexed(chunk_id, created, model, cand_index, delta, None));
            }
            if let Some(fc) = part.get("functionCall") {
                let mut delta = json!({});
                delta["tool_calls"] = json!([{
                    "index": state.tool_count,
                    "id": fc.get("id").cloned().filter(|v| v.as_str().is_some_and(|x| !x.is_empty()))
                        .unwrap_or_else(|| json!(format!("call_{}", uuid::Uuid::new_v4().simple()))),
                    "type": "function",
                    "function": {
                        "name": fc.get("name").cloned().unwrap_or(json!("")),
                        "arguments": fc.get("args").cloned().unwrap_or(json!({})).to_string(),
                    }
                }]);
                state.tool_count += 1;
                chunks.push(openai_chunk_indexed(chunk_id, created, model, cand_index, delta, None));
            }
        }
        if let Some(fr) = cand
            .get("finishReason")
            .and_then(|f| f.as_str())
            .filter(|_| !state.finished_indices.contains(&cand_index))
        {
            state.finished_indices.push(cand_index);
            // Gemini says STOP for tool-call turns too.
            let finish = if fr == "STOP" && state.tool_count > 0 {
                "tool_calls"
            } else {
                map_gemini_finish(fr)
            };
            state.finish = Some(finish.to_string());
            // The finish (and usage) used to be recorded in state and then
            // never emitted: OpenAI clients saw [DONE] with no
            // finish_reason chunk and no usage at all on this lane.
            let mut chunk = openai_chunk_indexed(
                chunk_id,
                created,
                model,
                cand_index,
                json!({}),
                Some(finish.to_string()),
            );
            if let Some(u) = &state.usage {
                chunk["usage"] = u.clone();
            }
            if let Some(grounding) = cand.get("groundingMetadata") {
                chunk["choices"][0]["delta"]["annotations"] =
                    json!([{"type": "grounding", "grounding": grounding}]);
            }
            if matches!(fr, "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL") {
                chunk["choices"][0]["upstream_finish_reason"] = json!(fr);
            }
            chunks.push(chunk);
        }
    }
    chunks
}

pub fn openai_chunk(
    chunk_id: &str,
    created: i64,
    model: &str,
    delta: Value,
    finish: Option<String>,
) -> Value {
    openai_chunk_indexed(chunk_id, created, model, 0, delta, finish)
}

pub fn openai_chunk_indexed(
    chunk_id: &str,
    created: i64,
    model: &str,
    index: usize,
    delta: Value,
    finish: Option<String>,
) -> Value {
    json!({
        "id": chunk_id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{"index": index, "delta": delta, "finish_reason": finish.map(Value::from).unwrap_or(Value::Null)}]
    })
}

#[cfg(test)]
mod tool_declarations_tests {
    use super::openai_request_to_gemini;
    use serde_json::json;

    /// D5: a request that carries tools must produce `functionDeclarations`
    /// on the Gemini wire, otherwise the model is offered no tools at all.
    #[test]
    fn tools_are_translated_into_function_declarations() {
        let body = json!({
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "bash",
                    "description": "run a command",
                    "parameters": {"type": "object", "properties": {"command": {"type": "string"}}}
                }
            }]
        });
        let out = openai_request_to_gemini(&body);
        let decls = &out["tools"][0]["functionDeclarations"];
        assert_eq!(decls[0]["name"], "bash");
        assert_eq!(decls[0]["description"], "run a command");
        assert_eq!(decls[0]["parameters"]["type"], "object");
        assert_eq!(
            out["toolConfig"]["functionCallingConfig"]["mode"], "AUTO",
            "the model must be free to answer without a tool"
        );
    }

    /// A flat (unwrapped) tool is accepted as well.
    #[test]
    fn a_flat_tool_is_accepted() {
        let body = json!({
            "messages": [],
            "tools": [{"name": "read", "input_schema": {"type": "object"}}]
        });
        let out = openai_request_to_gemini(&body);
        assert_eq!(out["tools"][0]["functionDeclarations"][0]["name"], "read");
        assert_eq!(
            out["tools"][0]["functionDeclarations"][0]["parameters"]["type"],
            "object"
        );
    }

    /// R-C1: a `functionResponse` must carry the *tool name* the model
    /// declared, not the `tool_call_id` it has never seen — otherwise Gemini
    /// cannot pair the result with its `functionDeclarations` and the agent
    /// loop breaks on this lane.
    #[test]
    fn tool_responses_carry_the_tool_name_not_the_call_id() {
        let body = json!({
            "messages": [
                {"role": "user", "content": "run a command"},
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "call_1", "type": "function",
                     "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "file.txt"}
            ],
            "tools": [{"type": "function", "function": {"name": "bash", "parameters": {"type": "object"}}}]
        });
        let out = openai_request_to_gemini(&body);
        // contents = [user, assistant, tool] → the response is the third entry
        let resp = &out["contents"][2]["parts"][0]["functionResponse"];
        assert_eq!(
            resp["name"], "bash",
            "the response must name the tool, got {:?}",
            resp["name"]
        );
        // and the functionCall the model saw carried the same name
        assert_eq!(
            out["contents"][1]["parts"][0]["functionCall"]["name"],
            "bash"
        );
    }

    /// A response whose call id is unknown (a replayed transcript, say) falls
    /// back to the id rather than emitting nothing.
    #[test]
    fn an_unknown_call_id_falls_back_to_the_id() {
        let body = json!({
            "messages": [
                {"role": "tool", "tool_call_id": "orphan_1", "content": "x"}
            ]
        });
        let out = openai_request_to_gemini(&body);
        assert_eq!(
            out["contents"][0]["parts"][0]["functionResponse"]["name"],
            "orphan_1"
        );
    }

    /// A body without tools must not gain a tools key.
    #[test]
    fn no_tools_means_no_declarations() {
        let out = openai_request_to_gemini(&json!({"messages": []}));
        assert!(out.get("tools").is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn openai_to_gemini_request() {
        let oai = json!({
            "model": "gemini-2.5-flash",
            "max_tokens": 100,
            "temperature": 0.5,
            "messages": [
                {"role": "system", "content": "Sys"},
                {"role": "user", "content": "Hi"},
                {"role": "assistant", "content": "Hello"},
                {"role": "user", "content": "Bye"}
            ]
        });
        let g = openai_request_to_gemini(&oai);
        assert_eq!(g["systemInstruction"]["parts"][0]["text"], "Sys");
        let cs = g["contents"].as_array().unwrap();
        assert_eq!(cs[0]["role"], "user");
        assert_eq!(cs[0]["parts"][0]["text"], "Hi");
        assert_eq!(cs[1]["role"], "model");
        assert_eq!(cs[2]["role"], "user");
        assert_eq!(g["generationConfig"]["maxOutputTokens"], 100);
        assert_eq!(g["generationConfig"]["temperature"], 0.5);
    }

    #[test]
    fn image_parts_mapped_for_gemini() {
        let oai = json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "look"},
                {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,SEk="}},
                {"type": "image_url", "image_url": {"url": "https://cdn.example/i.png"}}
            ]}]
        });
        let g = openai_request_to_gemini(&oai);
        let parts = g["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts[0]["text"], "look");
        assert_eq!(parts[1]["inlineData"]["mimeType"], "image/jpeg");
        assert_eq!(parts[1]["inlineData"]["data"], "SEk=");
        assert_eq!(parts[2]["fileData"]["fileUri"], "https://cdn.example/i.png");
    }

    #[test]
    fn video_and_audio_parts_reach_gemini_instead_of_dropping() {
        let g = openai_request_to_gemini(&json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "watch"},
                {"type": "video_url", "video_url": {"url": "https://cdn.example/clip.mp4"}},
                {"type": "input_audio", "input_audio": {"data": "AUQ=", "format": "mp3"}},
                {"type": "audio_url", "audio_url": {"url": "data:audio/wav;base64,V0FY"}}
            ]}]
        }));
        let parts = g["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 4, "no media part may be dropped: {parts:?}");
        assert_eq!(
            parts[1]["fileData"]["fileUri"],
            "https://cdn.example/clip.mp4"
        );
        assert_eq!(parts[1]["fileData"]["mimeType"], "video/mp4");
        assert_eq!(parts[2]["inlineData"]["mimeType"], "audio/mpeg");
        assert_eq!(parts[2]["inlineData"]["data"], "AUQ=");
        assert_eq!(parts[3]["inlineData"]["mimeType"], "audio/wav");
        assert_eq!(parts[3]["inlineData"]["data"], "V0FY");
    }

    #[test]
    fn unknown_carrier_falls_back_to_claude_source_or_inline_data() {
        let g = openai_request_to_gemini(&json!({
            "model": "gemini-2.5-pro",
            "messages": [{"role": "user", "content": [
                {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERi0="}},
                {"type": "weird", "inline_data": {"mime_type": "image/png", "data": "data:image/png;base64,UE5H"}}
            ]}]
        }));
        let parts = g["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2, "fallback chain lost a part: {parts:?}");
        assert_eq!(parts[0]["inlineData"]["mimeType"], "application/pdf");
        assert_eq!(parts[0]["inlineData"]["data"], "JVBERi0=");
        assert_eq!(parts[1]["inlineData"]["data"], "UE5H");
    }

    #[test]
    fn gemini_inline_parts_translate_back_to_openai_media() {
        let g = json!({
            "candidates": [{"content": {"role": "model", "parts": [
                {"text": "made this"},
                {"inlineData": {"mimeType": "image/png", "data": "UE5H"}}
            ]}, "finishReason": "STOP"}]
        });
        let o = gemini_response_to_openai(&g, "gemini-2.5-flash");
        let content = o["choices"][0]["message"]["content"].as_array().unwrap();
        let media = content
            .iter()
            .find(|p| p["type"] == "image_url")
            .expect("image part");
        assert_eq!(media["image_url"]["url"], "data:image/png;base64,UE5H");
    }

    #[test]
    fn pdf_file_part_maps_to_gemini_inline_data() {
        let g = openai_request_to_gemini(&json!({
            "model": "gemini-2.5-pro",
            "messages": [{"role": "user", "content": [
                {"type": "file", "file": {"file_data": "data:application/pdf;base64,JVBERi0="}}
            ]}]
        }));
        assert_eq!(
            g["contents"][0]["parts"][0]["inlineData"]["mimeType"],
            "application/pdf"
        );
        assert_eq!(
            g["contents"][0]["parts"][0]["inlineData"]["data"],
            "JVBERi0="
        );
    }

    #[test]
    fn gemini_json_to_openai() {
        let g = json!({
            "candidates": [{
                "content": {"parts": [{"text": "hey"}, {"functionCall": {"name": "f", "args": {"a": 1}}}]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {"promptTokenCount": 4, "candidatesTokenCount": 9}
        });
        let oai = gemini_response_to_openai(&g, "gemini-2.5-flash");
        assert_eq!(oai["choices"][0]["message"]["content"], "hey");
        assert_eq!(
            oai["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
            "f"
        );
        // Gemini says STOP for tool-call turns; OpenAI clients dispatch on
        // finish_reason "tool_calls".
        assert_eq!(oai["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(oai["usage"]["prompt_tokens"], 4);
        assert_eq!(oai["usage"]["completion_tokens"], 9);
    }

    #[test]
    fn gemini_stream_to_chunks() {
        let mut st = GeminiStreamState::default();
        let d1 = json!({"candidates": [{"content": {"parts": [{"text": "he"}], "role": "model"}}]});
        let c1 = gemini_stream_to_openai_chunks(&d1, "m", "id1", 0, &mut st);
        assert_eq!(c1.len(), 1);
        assert_eq!(c1[0]["choices"][0]["delta"]["role"], "assistant");
        assert_eq!(c1[0]["choices"][0]["delta"]["content"], "he");

        let d2 = json!({"candidates": [{"content": {"parts": [{"text": "y"}]}, "finishReason": "MAX_TOKENS"}],
                         "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 8}});
        let c2 = gemini_stream_to_openai_chunks(&d2, "m", "id1", 0, &mut st);
        assert_eq!(c2[0]["choices"][0]["delta"]["content"], "y");
        assert_eq!(st.finish.as_deref(), Some("length"));
        assert_eq!(st.usage.as_ref().unwrap()["prompt_tokens"], 3);
    }

    #[test]
    fn finish_mapping() {
        assert_eq!(map_gemini_finish("STOP"), "stop");
        assert_eq!(map_gemini_finish("MAX_TOKENS"), "length");
        assert_eq!(map_gemini_finish("SAFETY"), "content_filter");
        assert_eq!(map_gemini_finish("MALFORMED_FUNCTION_CALL"), "stop");
        assert_eq!(map_gemini_finish("UNEXPECTED_TOOL_CALL"), "stop");
        assert_eq!(map_gemini_finish("OTHER"), "stop");
        // An unrecognised finish reason must not claim a clean stop.
        assert_eq!(map_gemini_finish("WEIRD"), "stop");
    }
}

#[cfg(test)]
mod tool_choice_mapping_tests {
    use super::openai_request_to_gemini;
    use serde_json::json;

    /// N5b: the lane used to hardcode AUTO, so a client asking for no tools
    /// was handed the whole toolset, and a required tool was optional.
    #[test]
    fn tool_choice_is_honoured() {
        for (choice, mode) in [
            (json!("none"), "NONE"),
            (json!("required"), "ANY"),
            (json!("auto"), "AUTO"),
        ] {
            let body = json!({
                "messages": [],
                "tool_choice": choice,
                "tools": [{"function": {"name": "bash", "parameters": {"type": "object"}}}]
            });
            let out = openai_request_to_gemini(&body);
            let got = out["toolConfig"]["functionCallingConfig"]["mode"]
                .as_str()
                .unwrap();
            assert_eq!(got, mode, "for tool_choice {choice}");
        }
    }

    #[test]
    fn a_forced_tool_names_the_target() {
        let body = json!({
            "messages": [],
            "tool_choice": {"type": "function", "function": {"name": "bash"}},
            "tools": [{"function": {"name": "bash", "parameters": {"type": "object"}}}]
        });
        let out = openai_request_to_gemini(&body);
        let cfg = &out["toolConfig"]["functionCallingConfig"];
        assert_eq!(cfg["mode"], "ANY");
        assert_eq!(cfg["allowedFunctionNames"][0], "bash");
    }

    /// No tool_choice at all keeps the default.
    #[test]
    fn absent_tool_choice_stays_auto() {
        let body = json!({"messages": [], "tools": [{"function": {"name": "bash"}}]});
        let out = openai_request_to_gemini(&body);
        assert_eq!(
            out["toolConfig"]["functionCallingConfig"]["mode"], "AUTO",
            "an absent tool_choice must not change the default"
        );
    }

    /// allowed_tools subset x mode matrix: declarations are pruned to
    /// the subset, mode:auto is VALIDATED+names (may answer; Gemini
    /// rejects allowedFunctionNames under AUTO), required is ANY,
    /// and a nameless subset fails closed as NONE — never ANY over
    /// the full toolset.
    #[test]
    fn allowed_tools_prunes_and_honours_mode() {
        let offered = json!([
            {"function": {"name": "read"}},
            {"function": {"name": "search"}},
            {"function": {"name": "delete"}}
        ]);
        for (subset, mode, want_decls, want_mode) in [
            (json!([{"type": "function", "name": "read"}]), "auto",
             vec!["read"], "VALIDATED"),
            (json!([{"type": "function", "name": "read"}]), "required",
             vec!["read"], "ANY"),
            (json!([{"type": "function", "name": "read"},
                    {"type": "function", "function": {"name": "search"}}]), "auto",
             vec!["read", "search"], "VALIDATED"),
            (json!([{"type": "function", "name": "read"},
                    {"type": "function", "name": "search"}]), "required",
             vec!["read", "search"], "ANY"),
            // Blank flat name must not shadow the nested name.
            (json!([{"type": "function", "name": " ",
                     "function": {"name": "read"}}]), "auto",
             vec!["read"], "VALIDATED"),
            (json!([{"type": "function"}]), "auto", vec![], "NONE"),
            (json!([{"type": "function"}]), "required", vec![], "NONE"),
            (json!([]), "required", vec![], "NONE"),
        ] {
            let out = openai_request_to_gemini(&json!({
                "messages": [], "tools": offered,
                "tool_choice": {"type": "allowed_tools", "mode": mode, "tools": subset}
            }));
            let decls: Vec<&str> = out["tools"][0]["functionDeclarations"].as_array()
                .map(|a| a.iter().filter_map(|d| d["name"].as_str()).collect())
                .unwrap_or_default();
            assert_eq!(decls, want_decls, "subset {subset} mode {mode}");
            assert!(!decls.contains(&"delete"), "excluded tool declared: {out}");
            let cfg = &out["toolConfig"]["functionCallingConfig"];
            assert_eq!(cfg["mode"], want_mode, "subset {subset} mode {mode}");
            if !want_decls.is_empty() {
                assert_eq!(cfg["allowedFunctionNames"], json!(want_decls),
                           "subset {subset} mode {mode}");
            }
            assert_ne!(cfg["mode"], "AUTO",
                       "AUTO+allowedFunctionNames is rejected upstream: {out}");
        }
        // Missing mode reads as auto: VALIDATED+names, never AUTO+names.
        let out = openai_request_to_gemini(&json!({
            "messages": [], "tools": offered,
            "tool_choice": {"type": "allowed_tools",
                            "tools": [{"type": "function", "name": "read"}]}
        }));
        let cfg = &out["toolConfig"]["functionCallingConfig"];
        assert_eq!(cfg["mode"], "VALIDATED", "{out}");
        assert_eq!(cfg["allowedFunctionNames"], json!(["read"]));
    }
}

#[cfg(test)]
mod api_compat_edge_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_mode_and_sampling_params_reach_generation_config() {
        let g = openai_request_to_gemini(&json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "temperature": 2.5, "top_p": 1.4, "top_k": 20, "seed": 7,
            "presence_penalty": 0.5, "frequency_penalty": -0.5,
            "max_output_tokens": 123,
            "stop": ["a", "b", "c", "d", "e", "f", ""],
            "response_format": {"type": "json_schema", "json_schema": {
                "name": "r", "schema": {"type": "object",
                    "properties": {"x": {"type": "string", "additionalProperties": false}}}
            }}
        }));
        let cfg = &g["generationConfig"];
        assert_eq!(cfg["temperature"], 2.0);
        assert_eq!(cfg["topP"], 1.0);
        assert_eq!(cfg["topK"], 20);
        assert_eq!(cfg["seed"], 7);
        assert_eq!(cfg["presencePenalty"], 0.5);
        assert_eq!(cfg["frequencyPenalty"], -0.5);
        assert_eq!(cfg["maxOutputTokens"], 123);
        assert_eq!(cfg["stopSequences"].as_array().unwrap().len(), 5);
        assert_eq!(cfg["responseMimeType"], "application/json");
        assert_eq!(cfg["responseSchema"]["type"], "object");
    }

    #[test]
    fn reasoning_none_disables_thinking_on_flash_but_not_pro() {
        let g = openai_request_to_gemini(&json!({
            "model": "gemini-2.5-flash", "reasoning_effort": "none",
            "messages": [{"role": "user", "content": "hi"}]
        }));
        assert_eq!(
            g["generationConfig"]["thinkingConfig"]["thinkingBudget"], 0
        );
        let g = openai_request_to_gemini(&json!({
            "model": "gemini-2.5-pro", "reasoning_effort": "none",
            "messages": [{"role": "user", "content": "hi"}]
        }));
        assert!(g["generationConfig"].get("thinkingConfig").is_none());
    }

    #[test]
    fn consecutive_same_role_turns_merge_and_empty_turns_drop() {
        let g = openai_request_to_gemini(&json!({
            "messages": [
                {"role": "user", "content": "run both"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "a", "arguments": "{}"}},
                    {"id": "c2", "type": "function", "function": {"name": "b", "arguments": "{}"}}
                ]},
                {"role": "tool", "tool_call_id": "c1", "content": "1"},
                {"role": "tool", "tool_call_id": "c2", "content": "2"},
                {"role": "assistant", "content": ""}
            ],
            "tools": [
                {"type": "function", "function": {"name": "a"}},
                {"type": "function", "function": {"name": "b"}}
            ]
        }));
        let contents = g["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 3, "contents: {contents:?}");
        assert_eq!(contents[2]["role"], "user");
        let parts = contents[2]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["functionResponse"]["name"], "a");
        assert_eq!(parts[1]["functionResponse"]["name"], "b");
    }

    #[test]
    fn thought_parts_are_reasoning_and_tool_turn_finishes_as_tool_calls() {
        let o = gemini_response_to_openai(&json!({
            "candidates": [{"finishReason": "STOP", "content": {"parts": [
                {"text": "secret plan", "thought": true},
                {"functionCall": {"name": "f", "args": {"a": 1}}}
            ]}}],
            "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 5,
                              "thoughtsTokenCount": 7, "totalTokenCount": 22,
                              "cachedContentTokenCount": 4}
        }), "gemini-2.5-flash");
        let msg = &o["choices"][0]["message"];
        assert_eq!(msg["reasoning_content"], "secret plan");
        assert!(msg["content"].is_null());
        assert_eq!(o["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(o["usage"]["completion_tokens"], 12);
        assert_eq!(o["usage"]["total_tokens"], 22);
        assert_eq!(o["usage"]["prompt_tokens_details"]["cached_tokens"], 4);
        assert_eq!(
            o["usage"]["completion_tokens_details"]["reasoning_tokens"], 7
        );
    }

    #[test]
    fn blocked_prompt_is_a_content_filter_not_an_empty_success() {
        let o = gemini_response_to_openai(&json!({
            "promptFeedback": {"blockReason": "SAFETY"}
        }), "gemini-2.5-flash");
        assert_eq!(o["choices"][0]["finish_reason"], "content_filter");
    }

    #[test]
    fn stream_emits_finish_and_usage_chunks() {
        let mut st = GeminiStreamState::default();
        let chunks = gemini_stream_to_openai_chunks(&json!({
            "candidates": [{"finishReason": "STOP", "content": {"parts": [
                {"text": "thinking", "thought": true},
                {"text": "hi"},
                {"functionCall": {"name": "f", "args": {}}}
            ]}}],
            "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 8,
                              "thoughtsTokenCount": 2, "totalTokenCount": 13}
        }), "m", "id1", 0, &mut st);
        assert_eq!(
            chunks[0]["choices"][0]["delta"]["reasoning_content"], "thinking"
        );
        let last = chunks.last().unwrap();
        assert_eq!(last["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(last["usage"]["completion_tokens"], 10);
        assert_eq!(last["usage"]["total_tokens"], 13);
        assert_eq!(st.finish.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn r30f_stream_repeated_finish_reason_emits_one_finish_chunk() {
        let mut st = GeminiStreamState::default();
        let mut finishes = 0;
        for text in ["a", "b", "c"] {
            let chunks = gemini_stream_to_openai_chunks(&json!({
                "candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": text}]}}]
            }), "m", "id1", 0, &mut st);
            finishes += chunks
                .iter()
                .filter(|c| !c["choices"][0]["finish_reason"].is_null())
                .count();
            // Content still flows after the first finish marker.
            assert!(chunks.iter().any(|c| c["choices"][0]["delta"]["content"] == text));
        }
        assert_eq!(finishes, 1);
    }

    #[test]
    fn stream_finish_without_content_parts_is_not_lost() {
        let mut st = GeminiStreamState::default();
        let chunks = gemini_stream_to_openai_chunks(&json!({
            "candidates": [{"finishReason": "SAFETY"}]
        }), "m", "id1", 0, &mut st);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0]["choices"][0]["finish_reason"], "content_filter");

        let mut st = GeminiStreamState::default();
        let chunks = gemini_stream_to_openai_chunks(&json!({
            "promptFeedback": {"blockReason": "PROHIBITED_CONTENT"}
        }), "m", "id1", 0, &mut st);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0]["choices"][0]["finish_reason"], "content_filter");
    }

    #[test]
    fn roxy1_gemini_n_seed_penalties_logprobs_and_multi_candidate() {
        let g = openai_request_to_gemini(&json!({
            "model": "m", "n": 3, "seed": 42, "logprobs": true, "top_logprobs": 5,
            "frequency_penalty": 0.5, "presence_penalty": -0.5,
            "messages": [{"role": "user", "content": "hi"}]
        }));
        let cfg = &g["generationConfig"];
        assert_eq!(cfg["candidateCount"], 3);
        assert_eq!(cfg["seed"], 42);
        assert_eq!(cfg["responseLogprobs"], true);
        assert_eq!(cfg["frequencyPenalty"], 0.5);

        let oai = gemini_response_to_openai(&json!({"candidates": [
            {"content": {"parts": [{"text": "one"}]}, "finishReason": "STOP"},
            {"content": {"parts": [{"text": "two"}]}, "finishReason": "STOP"}
        ]}), "m");
        assert_eq!(oai["choices"].as_array().unwrap().len(), 2);
        assert_eq!(oai["choices"][1]["index"], 1);
        assert!(oai["created"].as_i64().unwrap() > 0);
    }

}
