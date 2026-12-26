//! Output-token budget policy.
//!
//! Parity with `open-sse/translator/helpers/maxTokensHelper.ts`,
//! `open-sse/translator/helpers/thinkingBudget.ts` and the
//! `outputTokenBudget.ts` coercion gate. Pure functions only — no `AppState`.
//!
//! Ordering invariant shared with upstream:
//! default/floor at translation (per spoke) → provider+model clamp → coercion.
//! Coercion must never run before the floor, or `max_tokens: 0` would be
//! deleted instead of defaulted.

use serde_json::{json, Value};

/// `constants.ts:188` — applied when the client sent no usable cap.
pub const DEFAULT_MAX_TOKENS: i64 = 64_000;
/// `constants.ts:191` — floor applied to tool-calling requests.
pub const DEFAULT_MIN_TOKENS: i64 = 32_000;

#[derive(Clone, Copy, Debug, Default)]
pub struct MaxTokensOptions {
    /// Keep a positive explicit client cap instead of raising it to the tool floor.
    pub honor_explicit_cap: bool,
}

/// Provider-wide hard ceilings (`constants.ts:193-199`).
///
/// `DEFAULT_PROVIDER_MAX_TOKENS` (`constants.ts:201`) is dead upstream and
/// intentionally absent here.
pub fn provider_max_tokens(provider: &str) -> Option<i64> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "groq" | "openai" => Some(16_384),
        "anthropic" | "gemini" | "sensenova" => Some(65_536),
        _ => None,
    }
}

/// Rule-based endpoint clamps (`paramSupport.ts:126-154`).
pub fn endpoint_max_output_cap(provider: &str, model: &str) -> Option<i64> {
    let p = provider.trim().to_ascii_lowercase();
    let m = model.trim().to_ascii_lowercase();
    let leaf = m.rsplit('/').next().unwrap_or(&m);
    match (p.as_str(), leaf) {
        ("volcengine", "kimi-k2-5-260127") => Some(32_768),
        ("zai" | "glm", "glm-4.6v") => Some(32_768),
        ("azure-openai" | "azure-ai", m) if m.starts_with("gpt-4o-mini") => Some(16_384),
        _ => None,
    }
}

/// `body.max_tokens ?? body.max_completion_tokens` (`maxTokensHelper.ts:18`).
///
/// Returns the raw numeric value; fractions are preserved so each caller can
/// decide whether to floor. `null` is skipped so the `??` fallthrough holds.
pub fn requested_output_tokens(body: &Value) -> Option<f64> {
    body.get("max_tokens")
        .filter(|v| !v.is_null())
        .or_else(|| body.get("max_completion_tokens").filter(|v| !v.is_null()))
        .and_then(Value::as_f64)
}

/// Truthiness mirroring the JS `||` the upstream helper relies on.
fn is_truthy_number(v: &Value) -> bool {
    v.as_f64().is_some_and(|n| n.is_finite() && n != 0.0)
}

/// `maxTokensHelper.ts:17-36`, transliterated.
pub fn adjust_max_tokens(body: &Value, opts: MaxTokensOptions) -> i64 {
    let requested = requested_output_tokens(body);
    let mut max_tokens: f64 = match requested {
        Some(v) if v.is_finite() && v != 0.0 => v,
        _ => DEFAULT_MAX_TOKENS as f64,
    };
    let has_explicit_cap = requested.is_some_and(|v| v.is_finite() && v > 0.0);
    let has_tools = body
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|t| !t.is_empty());

    if !(opts.honor_explicit_cap && has_explicit_cap) && has_tools {
        if max_tokens < DEFAULT_MIN_TOKENS as f64 {
            max_tokens = DEFAULT_MIN_TOKENS as f64;
        }
    }
    max_tokens.max(1.0).floor() as i64
}

/// Claude thinking contract (`thinkingBudget.ts:60-104`).
///
/// Returns the `max_tokens` to emit and, when the cap leaves no room for
/// reasoning, `None` so the caller drops `thinking` entirely.
pub fn fit_thinking_to_max_tokens(
    caller_max_tokens: i64,
    thinking: Option<&Value>,
    model_cap: Option<i64>,
) -> (i64, Option<Value>) {
    const MIN_BUDGET: i64 = 1_024;
    const MIN_ROOM: i64 = 1_024;
    let caller = caller_max_tokens.max(1);
    let requested_budget = thinking
        .and_then(|t| t.get("budget_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);

    if requested_budget <= 0 {
        let mt = model_cap.map_or(caller, |cap| caller.min(cap)).max(1);
        return (mt, thinking.cloned());
    }
    let room = caller.max(MIN_ROOM);
    let target = model_cap.map_or(room + requested_budget, |c| {
        (room + requested_budget).min(c)
    });
    let mut fitted = target - room;
    if fitted < MIN_BUDGET && room > MIN_ROOM {
        fitted = requested_budget.min(target - MIN_ROOM);
    }
    if fitted < MIN_BUDGET {
        let mt = model_cap.map_or(caller, |c| caller.min(c)).max(1);
        return (mt, None);
    }
    let mut adjusted = match thinking {
        Some(v) if v.is_object() => v.clone(),
        _ => json!({}),
    };
    if fitted < requested_budget {
        adjusted["budget_tokens"] = json!(fitted);
    }
    (target, Some(adjusted))
}

/// `outputTokenBudget.ts:21-27` — coercion + clamp, per spelling, in place.
///
/// Returns the field names actually changed (for the CONTEXT log line).
pub fn coerce_output_tokens(body: &mut Value, cap: i64) -> Vec<&'static str> {
    const FIELDS: [&str; 3] = ["max_tokens", "max_completion_tokens", "max_output_tokens"];
    let mut changed = Vec::new();
    let Some(map) = body.as_object_mut() else {
        return changed;
    };
    for field in FIELDS {
        let Some(value) = map.get(field) else {
            continue;
        };
        let Some(n) = value.as_f64() else { continue }; // non-number: untouched
        if !n.is_finite() || n <= 0.0 {
            map.remove(field); // invalid numeric limit: removed, not clamped
            changed.push(field);
            continue;
        }
        let capped = n.floor().min(cap.max(1) as f64);
        if capped != n {
            map.insert(field.into(), json!(capped as i64));
            changed.push(field);
        }
    }
    // Gemini dialect lives outside the chat spellings; keep the nested pass.
    if let Some(gen) = map
        .get_mut("generationConfig")
        .and_then(Value::as_object_mut)
    {
        if let Some(v) = gen.get("maxOutputTokens") {
            if let Some(n) = v.as_f64() {
                let capped = n.floor().min(cap.max(1) as f64);
                if capped != n {
                    gen["maxOutputTokens"] = json!(capped as i64);
                    changed.push("generationConfig.maxOutputTokens");
                }
            }
        }
    }
    changed
}

/// Request-side token count for window-fit math: upstream precedence
/// (`max_tokens` ?? `max_completion_tokens`), plus the Gemini nested path.
pub fn request_output_tokens(body: &Value) -> Option<i64> {
    requested_output_tokens(body)
        .or_else(|| body.get("max_output_tokens").and_then(Value::as_f64))
        .or_else(|| {
            body.get("generationConfig")?
                .get("maxOutputTokens")
                .and_then(Value::as_f64)
        })
        .filter(|n| n.is_finite())
        .map(|n| n.max(0.0) as i64)
}

/// `value` may be a positive token cap an upstream would accept as-is.
pub fn is_positive_cap(v: &Value) -> bool {
    is_truthy_number(v) && v.as_f64().is_some_and(|n| n > 0.0)
}

// ---------- media parts (parity: helpers/mediaContentParts.ts) ----------

/// `inlineData` ?? `inline_data`; `raw` = inline ?? `fileData` ?? `file_data`.
/// `??` semantics: an explicit null falls through to the next carrier.
pub fn media_data(part: &Value) -> (Option<&Value>, Option<&Value>) {
    let inline = part
        .get("inlineData")
        .filter(|v| !v.is_null())
        .or_else(|| part.get("inline_data").filter(|v| !v.is_null()));
    let raw = inline
        .or_else(|| part.get("fileData").filter(|v| !v.is_null()))
        .or_else(|| part.get("file_data").filter(|v| !v.is_null()));
    (inline, raw)
}

fn strip_data_uri(s: &str) -> &str {
    match s.find(',') {
        Some(i) if s.starts_with("data:") => &s[i + 1..],
        _ => s,
    }
}

/// Gemini part -> OpenAI content block. Inline media becomes a data URI; file
/// media keeps its URI. Dispatch is on the mime prefix, so video and audio stay
/// first-class instead of being coerced to `image_url`.
pub fn gemini_media_to_openai(part: &Value) -> Option<Value> {
    let (inline, raw) = media_data(part);
    let raw = raw?.as_object()?;
    let mime = raw
        .get("mimeType")
        .or_else(|| raw.get("mime_type"))
        .and_then(Value::as_str)
        .unwrap_or("application/octet-stream")
        .to_ascii_lowercase();

    let reference = if inline.is_some() {
        let data = raw.get("data").and_then(Value::as_str)?;
        format!("data:{mime};base64,{data}")
    } else {
        raw.get("fileUri")
            .or_else(|| raw.get("file_uri"))
            .and_then(Value::as_str)?
            .to_string()
    };

    if mime.starts_with("image/") {
        return Some(json!({"type": "image_url", "image_url": {"url": reference}}));
    }
    if mime.starts_with("video/") {
        return Some(json!({"type": "video_url", "video_url": {"url": reference}}));
    }
    if mime.starts_with("audio/") {
        if inline.is_some() {
            let data = raw.get("data").and_then(Value::as_str)?;
            let format = if mime == "audio/mpeg" {
                "mp3"
            } else {
                mime.strip_prefix("audio/").unwrap_or("")
            };
            return Some(json!({"type": "input_audio",
                "input_audio": {"data": data, "format": format}}));
        }
        return Some(json!({"type": "audio_url", "audio_url": {"url": reference}}));
    }
    let filename = if mime == "application/pdf" {
        "attachment.pdf"
    } else {
        "attachment"
    };
    Some(json!({"type": "file", "file": {"filename": filename, "file_data": reference}}))
}

/// OpenAI `video_url` / `input_video` part -> Gemini part. Data URIs become
/// inlineData; anything else becomes fileData, webm if the suffix says so.
pub fn video_part_to_gemini(part: &Value) -> Option<Value> {
    match part.get("type").and_then(Value::as_str) {
        Some("video_url") | Some("input_video") => {}
        _ => return None,
    }
    let raw = part
        .get("video_url")
        .or_else(|| part.get("url"))
        .or_else(|| part.get("input_video"))?;
    let url = match raw {
        Value::String(s) => s.as_str(),
        v => v.get("url")?.as_str()?,
    };
    if let Some(rest) = url.strip_prefix("data:") {
        // Only `video/*` payloads are inlineable; anything else falls through.
        if rest.starts_with("video/") {
            if let Some(sep) = rest.find(";base64,") {
                return Some(json!({"inlineData": {
                    "mimeType": &rest[..sep],
                    "data": &rest[sep + ";base64,".len()..]
                }}));
            }
        }
    }
    let lower = url.to_ascii_lowercase();
    let is_webm = lower.match_indices(".webm").any(|(i, m)| {
        matches!(
            lower[i + m.len()..].chars().next(),
            None | Some('?') | Some('#')
        )
    });
    let mime = if is_webm { "video/webm" } else { "video/mp4" };
    Some(json!({"fileData": {"mimeType": mime, "fileUri": url}}))
}

/// OpenAI `input_audio` / `audio` part -> Gemini inlineData.
pub fn audio_part_to_gemini(part: &Value) -> Option<Value> {
    match part.get("type").and_then(Value::as_str) {
        Some("input_audio") | Some("audio") => {}
        _ => return None,
    }
    let audio = part
        .get("input_audio")
        .or_else(|| part.get("audio"))
        .filter(|v| v.is_object())?;
    let data = audio.get("data").and_then(Value::as_str)?;
    if data.is_empty() {
        return None;
    }
    let format = audio
        .get("format")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("wav")
        .to_ascii_lowercase();
    let mime = if format == "mp3" {
        "audio/mpeg".to_string()
    } else {
        format!("audio/{format}")
    };
    Some(json!({"inlineData": {"mimeType": mime, "data": strip_data_uri(data)}}))
}

/// `audio_url` part -> Gemini inlineData. Only data URIs are inlineable.
pub fn audio_url_part_to_gemini(part: &Value) -> Option<Value> {
    if part.get("type").and_then(Value::as_str) != Some("audio_url") {
        return None;
    }
    let url = part
        .get("audio_url")
        .and_then(|a| a.get("url").or_else(|| a.as_str().map(|_| a)))
        .and_then(Value::as_str)?;
    let rest = url.strip_prefix("data:")?;
    let sep = rest.find(";base64,")?;
    let mime = &rest[..sep];
    let mime = if mime.contains('/') {
        mime
    } else {
        "audio/wav"
    };
    Some(json!({"inlineData": {"mimeType": mime, "data": &rest[sep + ";base64,".len()..]}}))
}

/// Gemini-native record (`inline_data`/`inlineData` on a non-part carrier) ->
/// Gemini part. Last-resort passthrough in the request fallback chain.
pub fn gemini_inline_passthrough(part: &Value) -> Option<Value> {
    let inline = part
        .get("inline_data")
        .or_else(|| part.get("inlineData"))
        .filter(|v| !v.is_null())?;
    let data = inline.get("data").and_then(Value::as_str)?;
    let mime = inline
        .get("mime_type")
        .or_else(|| inline.get("mimeType"))
        .and_then(Value::as_str)
        .unwrap_or("application/pdf");
    Some(json!({"inlineData": {"mimeType": mime, "data": strip_data_uri(data)}}))
}

/// Claude `{source: {type:"base64", media_type, data}}` -> Gemini inlineData.
pub fn claude_source_to_inline(part: &Value) -> Option<Value> {
    let src = part.get("source")?;
    if src.get("type").and_then(Value::as_str) != Some("base64") {
        return None;
    }
    let data = src.get("data").and_then(Value::as_str)?;
    let mime = src
        .get("media_type")
        .and_then(Value::as_str)
        .unwrap_or("application/octet-stream");
    Some(json!({"inlineData": {"mimeType": mime, "data": strip_data_uri(data)}}))
}

/// Raw base64 data string carrier -> Gemini inlineData under `mime`.
pub fn raw_data_string_to_inline(part: &Value, mime: &str) -> Option<Value> {
    let data = part.get("data").and_then(Value::as_str)?;
    if data.is_empty() {
        return None;
    }
    Some(json!({"inlineData": {"mimeType": mime, "data": strip_data_uri(data)}}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> MaxTokensOptions {
        MaxTokensOptions {
            honor_explicit_cap: true,
        }
    }

    #[test]
    fn a1_no_cap_no_tools_defaults_64000() {
        assert_eq!(adjust_max_tokens(&json!({"messages": []}), opts()), 64_000);
    }

    #[test]
    fn a2_tools_without_cap_keeps_default() {
        let b = json!({"tools": [{"type": "function"}]});
        assert_eq!(adjust_max_tokens(&b, opts()), 64_000);
    }

    #[test]
    fn a3_explicit_cap_of_one_survives_floor() {
        let b = json!({"tools": [{"type": "function"}], "max_tokens": 1});
        assert_eq!(adjust_max_tokens(&b, opts()), 1);
    }

    #[test]
    fn a4_max_completion_tokens_is_read() {
        let b = json!({"tools": [{"type": "function"}], "max_completion_tokens": 1});
        assert_eq!(adjust_max_tokens(&b, opts()), 1);
    }

    #[test]
    fn a6_zero_falls_back_to_default() {
        let b = json!({"tools": [{"type": "function"}], "max_tokens": 0});
        assert_eq!(adjust_max_tokens(&b, opts()), 64_000);
    }

    #[test]
    fn a7_negative_floors_to_min_when_tools_present() {
        let b = json!({"tools": [{"type": "function"}], "max_tokens": -5});
        assert_eq!(adjust_max_tokens(&b, opts()), 32_000);
    }

    #[test]
    fn a8_negative_without_tools_still_clamps_to_one() {
        let b = json!({"max_tokens": -36_398});
        assert_eq!(adjust_max_tokens(&b, opts()), 1);
    }

    #[test]
    fn a10_null_max_tokens_falls_through_to_completion_tokens() {
        let b = json!({"max_tokens": null, "max_completion_tokens": 700});
        assert_eq!(adjust_max_tokens(&b, opts()), 700);
    }

    #[test]
    fn a11_max_tokens_wins_over_max_completion_tokens() {
        let b = json!({"max_tokens": 64_000, "max_completion_tokens": 100});
        assert_eq!(adjust_max_tokens(&b, opts()), 64_000);
    }

    #[test]
    fn b1_floor_applies_without_honor_explicit_cap() {
        let b = json!({"tools": [{"type": "function"}], "max_tokens": 1});
        assert_eq!(adjust_max_tokens(&b, MaxTokensOptions::default()), 32_000);
    }

    #[test]
    fn provider_ceilings() {
        assert_eq!(provider_max_tokens("groq"), Some(16_384));
        assert_eq!(provider_max_tokens("OpenAI"), Some(16_384));
        assert_eq!(provider_max_tokens("anthropic"), Some(65_536));
        assert_eq!(provider_max_tokens("gemini"), Some(65_536));
        assert_eq!(provider_max_tokens("sensenova"), Some(65_536));
        assert_eq!(provider_max_tokens("mystery"), None);
    }

    #[test]
    fn endpoint_ceilings() {
        assert_eq!(endpoint_max_output_cap("zai", "glm-4.6v"), Some(32_768));
        assert_eq!(
            endpoint_max_output_cap("azure-openai", "gpt-4o-mini-2024"),
            Some(16_384)
        );
        assert_eq!(endpoint_max_output_cap("zai", "glm-4.7v"), None);
    }

    #[test]
    fn coercion_removes_non_positive_and_caps_oversize() {
        let mut b =
            json!({"max_tokens": 0, "max_completion_tokens": 999_999, "max_output_tokens": "x"});
        let changed = coerce_output_tokens(&mut b, 65_536);
        assert!(b.get("max_tokens").is_none());
        assert_eq!(b["max_completion_tokens"], 65_536);
        assert_eq!(b["max_output_tokens"], "x");
        assert_eq!(changed, vec!["max_tokens", "max_completion_tokens"]);
    }

    #[test]
    fn coercion_keeps_in_range_values() {
        let mut b = json!({"max_tokens": 4096});
        assert!(coerce_output_tokens(&mut b, 65_536).is_empty());
        assert_eq!(b["max_tokens"], 4096);
    }

    #[test]
    fn thinking_drops_when_cap_too_tight() {
        let t = json!({"type": "enabled", "budget_tokens": 8_192});
        let (mt, thinking) = fit_thinking_to_max_tokens(1_024, Some(&t), Some(1_024));
        assert_eq!(mt, 1_024);
        assert!(thinking.is_none());
    }

    #[test]
    fn thinking_budget_grows_caller_cap_to_fit() {
        // thinkingBudget.ts:60-104 grows max_tokens so the budget fits, rather
        // than mutilating the budget.
        let t = json!({"type": "enabled", "budget_tokens": 8_192});
        let (mt, thinking) = fit_thinking_to_max_tokens(4_096, Some(&t), None);
        assert_eq!(mt, 4_096 + 8_192);
        assert_eq!(thinking.unwrap()["budget_tokens"], 8_192);
    }

    #[test]
    fn thinking_budget_clamped_by_model_ceiling() {
        let t = json!({"type": "enabled", "budget_tokens": 8_192});
        let (mt, thinking) = fit_thinking_to_max_tokens(4_096, Some(&t), Some(6_000));
        assert_eq!(mt, 6_000);
        let budget = thinking.expect("room for reasoning")["budget_tokens"]
            .as_i64()
            .unwrap();
        assert!(
            budget < 8_192,
            "budget {budget} should be squeezed under the 6000 ceiling"
        );
    }

    #[test]
    fn request_output_tokens_gemini_nested() {
        let b = json!({"generationConfig": {"maxOutputTokens": 2048}});
        assert_eq!(request_output_tokens(&b), Some(2048));
    }
}

/// `schemaCoercion.ts:116-192` (`coerceSchemaNumericFields`) and 61-74
/// (`keepOpaqueObjectSchemasOpen`) — repair schema shapes known to trigger
/// provider validation errors. The fork-specific `required` repair removes
/// undeclared names; singleton `anyOf`/`oneOf` are unwrapped and opaque objects
/// are explicitly open.
pub fn coerce_tool_schema(schema: &Value) -> Value {
    let mut result = schema.clone();
    coerce_tool_schema_in_place(&mut result);
    result
}

fn coerce_tool_schema_in_place(schema: &mut Value) {
    if let Value::Array(entries) = schema {
        for entry in entries {
            coerce_tool_schema_in_place(entry);
        }
        return;
    }
    let replacement = 'coerce: {
        let Some(result) = schema.as_object_mut() else {
            return;
        };

        for field in [
            "properties",
            "patternProperties",
            "definitions",
            "$defs",
            "dependentSchemas",
        ] {
            if let Some(map) = result.get_mut(field).and_then(Value::as_object_mut) {
                for value in map.values_mut() {
                    coerce_tool_schema_in_place(value);
                }
            }
        }
        for field in [
            "items",
            "contains",
            "additionalProperties",
            "unevaluatedProperties",
            "propertyNames",
            "not",
            "if",
            "then",
            "else",
            "additionalItems",
            "contentSchema",
            "unevaluatedItems",
        ] {
            if let Some(value) = result.get_mut(field) {
                coerce_tool_schema_in_place(value);
            }
        }
        for field in ["prefixItems", "anyOf", "oneOf", "allOf"] {
            if let Some(values) = result.get_mut(field).and_then(Value::as_array_mut) {
                for value in values.iter_mut() {
                    coerce_tool_schema_in_place(value);
                }
            }
        }

        let property_names =
            result
                .get("properties")
                .and_then(Value::as_object)
                .map(|properties| {
                    properties
                        .keys()
                        .cloned()
                        .collect::<std::collections::HashSet<_>>()
                });
        if let Some(property_names) = property_names {
            if let Some(required) = result.get_mut("required").and_then(Value::as_array_mut) {
                required.retain(|name| {
                    name.as_str()
                        .is_some_and(|name| property_names.contains(name))
                });
            }
        }

        if result.len() == 1 {
            for keyword in ["anyOf", "oneOf"] {
                let singleton = result
                    .get(keyword)
                    .and_then(Value::as_array)
                    .is_some_and(|branches| branches.len() == 1);
                if singleton {
                    if let Some(Value::Array(mut branches)) = result.remove(keyword) {
                        break 'coerce branches.pop();
                    }
                }
            }
        }

        let is_object_schema = result.get("type").and_then(Value::as_str) == Some("object")
            || result.get("properties").is_some_and(Value::is_object);
        if is_object_schema && !result.contains_key("additionalProperties") {
            if !result.contains_key("properties") {
                result.insert("properties".into(), json!({}));
            }
            if result
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|p| p.is_empty())
            {
                result.insert("additionalProperties".into(), Value::Bool(true));
            }
        }

        None
    };
    if let Some(replacement) = replacement {
        *schema = replacement;
    }
}

#[cfg(test)]
mod schema_coercion_tests {
    use super::coerce_tool_schema;
    use serde_json::{json, Value};

    struct Fixture {
        input: Value,
        expected: Value,
    }

    fn fixtures() -> Vec<Fixture> {
        vec![
            Fixture {
                input: json!({"type":"object","properties":{"known":{"type":"string"}},"required":["known","missing"]}),
                expected: json!({"type":"object","properties":{"known":{"type":"string"}},"required":["known"]}),
            },
            Fixture {
                input: json!({"anyOf":[{"type":"string"}]}),
                expected: json!({"type":"string"}),
            },
            Fixture {
                input: json!({"oneOf":[{"type":"integer"}]}),
                expected: json!({"type":"integer"}),
            },
            Fixture {
                input: json!({"type":"object"}),
                expected: json!({"type":"object","properties":{},"additionalProperties":true}),
            },
            Fixture {
                input: json!({"properties":{}}),
                expected: json!({"properties":{},"additionalProperties":true}),
            },
            Fixture {
                input: json!({"type":"object","properties":{"x":{"anyOf":[{"type":"string"},{"type":"null"}]}}}),
                expected: json!({"type":"object","properties":{"x":{"anyOf":[{"type":"string"},{"type":"null"}]}}}),
            },
            Fixture {
                input: json!({"type":"object","properties":{"x":{"type":"string"}},"additionalProperties":false,"required":["x"]}),
                expected: json!({"type":"object","properties":{"x":{"type":"string"}},"additionalProperties":false,"required":["x"]}),
            },
        ]
    }

    #[test]
    fn coercion_recurses_in_place_semantics_at_depth() {
        // Nested required-filtering, singleton unwrap, and opaque-object
        // opening all apply at depth; non-schema payloads (`default`) are
        // not walked and pass through untouched.
        let input = json!({
            "type": "object",
            "properties": {
                "outer": {
                    "type": "object",
                    "properties": {
                        "inner": {"anyOf": [{"type": "object"}]},
                        "kept": {"type": "string", "default": {"anyOf": [{"type": "object"}]}}
                    },
                    "required": ["inner", "missing"]
                },
                "list": {"type": "array", "items": {"oneOf": [{"type": "integer"}]}}
            },
            "required": ["outer", "list", "gone"]
        });
        let expected = json!({
            "type": "object",
            "properties": {
                "outer": {
                    "type": "object",
                    "properties": {
                        "inner": {"type": "object", "properties": {}, "additionalProperties": true},
                        "kept": {"type": "string", "default": {"anyOf": [{"type": "object"}]}}
                    },
                    "required": ["inner"]
                },
                "list": {"type": "array", "items": {"type": "integer"}}
            },
            "required": ["outer", "list"]
        });
        assert_eq!(coerce_tool_schema(&input), expected);
        // Top-level arrays coerce element-wise.
        assert_eq!(
            coerce_tool_schema(&json!([{"anyOf": [{"type": "string"}]}, {"type": "object"}])),
            json!([{"type": "string"}, {"type": "object", "properties": {}, "additionalProperties": true}])
        );
    }

    #[test]
    fn coercion_fixtures_match_exact_expected_schemas() {
        for fixture in fixtures() {
            assert_eq!(
                coerce_tool_schema(&fixture.input),
                fixture.expected,
                "input: {}",
                fixture.input
            );
        }
    }
}
