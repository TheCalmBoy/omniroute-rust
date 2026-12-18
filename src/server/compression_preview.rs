//! `POST /v1/compression/preview` — dry-run one engine over a sample.
//!
//! The dashboard compression page has asked for this endpoint since it was
//! built; without it the preview panel could only show "backend pending".
//! Contract (what the UI sends and renders):
//!   request:  `{engine, config, sample}` — `sample` is marker text
//!             (`[system] …`, `[user] …`, `[assistant] …`,
//!             `[tool result] …`) or a messages array; `config` carries
//!             the same field names as `POST /v1/compression`.
//!   response: `{before, after, before_tokens, after_tokens, rules_fired}`
//!
//! Dry-run means dry: no provider call, no persistence, and LRC dump is
//! forced off so previewing never writes elided content to disk.

use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use std::sync::Arc;

const MAX_SAMPLE_BYTES: usize = 512 * 1024;

fn bad_request(message: String) -> Response {
    (
        axum::http::StatusCode::BAD_REQUEST,
        axum::Json(json!({ "error": { "message": message, "type": "invalid_request_error", "code": "bad_request" } })),
    )
        .into_response()
}

/// Split marker text into chat messages. Unknown markers and leading
/// prose become a user message, so any pasted transcript previews.
pub fn sample_to_messages(sample: &str) -> Vec<Value> {
    let mut messages: Vec<Value> = Vec::new();
    let mut role = "user".to_string();
    let mut buf = String::new();
    let flush = |messages: &mut Vec<Value>, role: &str, buf: &mut String| {
        let text = buf.trim().to_string();
        if !text.is_empty() {
            messages.push(json!({"role": role, "content": text}));
        }
        buf.clear();
    };
    for line in sample.lines() {
        let marker = [
            ("[system]", "system"),
            ("[user]", "user"),
            ("[assistant reasoning]", "assistant"),
            ("[assistant]", "assistant"),
            ("[tool result]", "tool"),
            ("[tool]", "tool"),
        ]
        .into_iter()
        .find(|(prefix, _)| line.starts_with(prefix));
        match marker {
            Some((prefix, next_role)) => {
                flush(&mut messages, &role, &mut buf);
                role = next_role.to_string();
                buf.push_str(line[prefix.len()..].trim_start());
                buf.push('\n');
            }
            None => {
                buf.push_str(line);
                buf.push('\n');
            }
        }
    }
    flush(&mut messages, &role, &mut buf);
    if messages.is_empty() {
        messages.push(json!({"role": "user", "content": sample}));
    }
    messages
}

/// Render messages back to the marker-text shape the sample arrived in.
pub fn messages_to_sample(messages: &[Value]) -> String {
    messages
        .iter()
        .map(|m| {
            let role = m.get("role").and_then(|r| r.as_str()).unwrap_or("user");
            let label = match role {
                "tool" => "tool result",
                other => other,
            };
            let content = match m.get("content") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Array(parts)) => parts
                    .iter()
                    .filter_map(|p| {
                        p.get("text")
                            .and_then(|t| t.as_str())
                            .map(str::to_string)
                            .or_else(|| {
                                p.get("content")
                                    .and_then(|c| c.as_str())
                                    .map(str::to_string)
                            })
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            // Tool calls retired by LRC live outside `content`; surface
            // them so the preview shows what the model would still see.
            let mut text = format!("[{label}] {content}");
            if let Some(calls) = m.get("tool_calls").and_then(|c| c.as_array()) {
                for call in calls {
                    if let Some(args) = call
                        .pointer("/function/arguments")
                        .and_then(|a| a.as_str())
                    {
                        text.push_str(&format!("\n[tool call] {args}"));
                    }
                }
            }
            text
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Apply the dashboard's config overrides onto a clone of the live
/// config. Unknown keys are ignored; known-but-invalid values error.
fn preview_config(
    base: &crate::compression::CompressionConfig,
    overrides: &Value,
) -> Result<crate::compression::CompressionConfig, String> {
    let mut c = base.clone();
    c.enabled = true;
    c.pipeline.clear();
    c.auto_trigger_tokens = 0;
    c.auto_trigger_pipeline.clear();
    // Dry-run: never write dump files for a preview.
    c.lrc_dump = false;
    let Some(obj) = overrides.as_object() else {
        return Ok(c);
    };
    if let Some(v) = obj.get("lrc_profile").and_then(|v| v.as_str()) {
        if crate::compression::lrc::Profile::parse(v).is_none() {
            return Err(format!("unknown lrc_profile: {v}"));
        }
        c.lrc_profile = v.to_string();
    }
    // Explicit null (or "preset" for the enum knobs) clears a stored
    // override back to the profile preset, matching POST
    // /v1/compression; absent keys leave the live value alone. Without
    // this, previewing "preset" silently previewed the old override.
    for (key, slot) in [
        ("lrc_schema", &mut c.lrc_schema_mode),
        ("lrc_reasoning", &mut c.lrc_trim_reasoning),
        ("lrc_filter", &mut c.lrc_filter),
    ] {
        match obj.get(key) {
            Some(Value::Null) => *slot = None,
            Some(v) => {
                if let Some(v) = v.as_str() {
                    *slot = if v == "preset" {
                        None
                    } else {
                        Some(v.to_string())
                    };
                }
            }
            None => {}
        }
    }
    for (key, slot) in [
        ("lrc_retire_args", &mut c.lrc_retire_args),
        ("lrc_dedupe_results", &mut c.lrc_dedupe_results),
        ("lrc_trim_assistant_text", &mut c.lrc_trim_assistant_text),
    ] {
        match obj.get(key) {
            Some(Value::Null) => *slot = None,
            Some(v) => {
                if let Some(v) = v.as_bool() {
                    *slot = Some(v);
                }
            }
            None => {}
        }
    }
    for (key, slot) in [
        ("lrc_args_min_tokens", &mut c.lrc_args_min_tokens),
        ("lrc_text_min_tokens", &mut c.lrc_text_min_tokens),
    ] {
        match obj.get(key) {
            Some(Value::Null) => *slot = None,
            Some(v) => {
                if let Some(v) = v.as_i64() {
                    *slot = Some(v);
                }
            }
            None => {}
        }
    }
    for (key, slot) in [
        ("lrc_recent_turns", &mut c.lrc_recent_turns),
        ("lrc_head_lines", &mut c.lrc_head_lines),
        ("lrc_tail_lines", &mut c.lrc_tail_lines),
    ] {
        match obj.get(key) {
            Some(Value::Null) => *slot = None,
            Some(v) => {
                if let Some(v) = v.as_u64() {
                    *slot = Some(v as usize);
                }
            }
            None => {}
        }
    }
    if let Some(v) = obj.get("rtk_max_lines").and_then(|v| v.as_u64()) {
        c.rtk_max_lines = (v as usize).clamp(10, 5000);
    }
    if let Some(v) = obj.get("min_message_length").and_then(|v| v.as_u64()) {
        c.min_message_length = v as usize;
    }
    if let Some(v) = obj.get("preserve_system_prompt").and_then(|v| v.as_bool()) {
        c.preserve_system_prompt = v;
    }
    if let Some(v) = obj.get("caveman_intensity").and_then(|v| v.as_str()) {
        if v != "lite" {
            return Err(format!(
                "caveman_intensity '{v}' was removed; only 'lite' survives"
            ));
        }
        c.caveman_intensity = v.to_string();
    }
    Ok(c)
}

pub async fn compression_preview(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let req: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return bad_request(format!("invalid JSON body: {e}")),
    };
    let engine = req
        .get("engine")
        .and_then(|v| v.as_str())
        .unwrap_or("lrc")
        .trim()
        .to_string();
    if crate::compression::Stage::parse(&engine).is_err()
        && engine != "off"
    {
        return bad_request(format!("unknown engine: {engine}"));
    }
    let (before, messages) = match req.get("sample") {
        Some(Value::String(sample)) => {
            if sample.len() > MAX_SAMPLE_BYTES {
                return bad_request("sample too large".into());
            }
            (sample.clone(), sample_to_messages(sample))
        }
        Some(Value::Array(messages)) => {
            let before = messages_to_sample(messages);
            if before.len() > MAX_SAMPLE_BYTES {
                return bad_request("sample too large".into());
            }
            (before, messages.clone())
        }
        _ => match req.get("messages").and_then(|m| m.as_array()) {
            Some(messages) => {
                let before = messages_to_sample(messages);
                if before.len() > MAX_SAMPLE_BYTES {
                    return bad_request("sample too large".into());
                }
                (before, messages.clone())
            }
            None => return bad_request("sample is required".into()),
        },
    };
    let live = state
        .compression_config
        .read()
        .map(|c| c.clone())
        .unwrap_or_else(|_| state.config.compression.clone());
    let config = match preview_config(
        &live,
        req.get("config").unwrap_or(&Value::Null),
    ) {
        Ok(c) => c,
        Err(e) => return bad_request(e),
    };
    let body = json!({"messages": messages});
    let before_tokens = crate::compression::estimate_message_tokens(&body);
    let applied = crate::compression::apply(&body, &config, Some(&engine));
    let after_messages = applied
        .body
        .get("messages")
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default();
    let after = messages_to_sample(&after_messages);
    let after_tokens = crate::compression::estimate_message_tokens(&applied.body);
    let rules_fired: Vec<String> = applied
        .stats
        .as_ref()
        .map(|s| {
            s.rules_applied.clone()
        })
        .unwrap_or_default();
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({
            "engine": engine,
            "before": before,
            "after": after,
            "before_tokens": before_tokens,
            "after_tokens": after_tokens,
            "rules_fired": rules_fired,
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_sample_round_trips_roles() {
        let sample = "[system] be terse\n\n[user] hi\n\n[tool result] output\nline2\n\n[assistant] done";
        let messages = sample_to_messages(sample);
        let roles: Vec<&str> = messages
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, vec!["system", "user", "tool", "assistant"]);
        assert!(messages_to_sample(&messages).contains("[tool result] output"));
    }

    #[test]
    fn preview_config_forces_dry_run() {
        let base = crate::compression::CompressionConfig::default();
        let config = preview_config(&base, &json!({"lrc_profile": "extreme"})).unwrap();
        assert!(config.enabled);
        assert!(!config.lrc_dump, "preview must never write dump files");
        assert_eq!(config.lrc_profile, "extreme");
        assert!(preview_config(&base, &json!({"caveman_intensity": "ultra"})).is_err());
    }

    #[test]
    fn preview_config_null_clears_overrides_to_preset() {
        let mut base = crate::compression::CompressionConfig::default();
        base.lrc_schema_mode = Some("prune".into());
        base.lrc_recent_turns = Some(9);
        base.lrc_retire_args = Some(false);
        let config = preview_config(
            &base,
            &json!({"lrc_schema": "preset", "lrc_recent_turns": null, "lrc_retire_args": null}),
        )
        .unwrap();
        assert_eq!(config.lrc_schema_mode, None);
        assert_eq!(config.lrc_recent_turns, None);
        assert_eq!(config.lrc_retire_args, None);
        // Absent keys keep the stored override.
        let config = preview_config(&base, &json!({})).unwrap();
        assert_eq!(config.lrc_schema_mode.as_deref(), Some("prune"));
        assert_eq!(config.lrc_recent_turns, Some(9));
    }
}
