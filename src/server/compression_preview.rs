//! `POST /v1/compression/preview` — dry-run compression over a sample.
//!
//! Preferred contract (what the dashboard should send): preview the
//! *current configured stack* from the settings draft, not one engine
//! in isolation — a single-engine preview of e.g. RTK over a short
//! sample honestly reports 0% and tells the user nothing about what
//! their saved settings would do.
//!   request:  `{config, sample?}` (or `engine: "stack"`) — `config`
//!             is the unsaved settings draft with the same field names
//!             as `POST /v1/compression`, including `enabled`,
//!             `default_mode`, `pipeline`, `auto_trigger_*` and
//!             `lrc_profile`; absent fields fall back to the live
//!             config, explicit `pipeline: []` clears the stack back
//!             to `default_mode`. An explicit `lrc_profile` in the
//!             draft also re-profiles any `lrc:*` stage, so changing
//!             the preset selector previews the new preset.
//!             `sample` is marker text (`[system] …`, `[user] …`,
//!             `[assistant] …`, `[tool result] …`) or a messages
//!             array; omitted/empty (or `use_sample: true`) uses the
//!             backend fixture [`preview_sample`], whose tool output
//!             is long enough to actually trigger RTK's line cap.
//!   response: `{mode: "stack", pipeline, source, stages:
//!             [{stage, before_tokens, after_tokens, saved_tokens,
//!             savings_percent, skipped_idempotent, reverted}],
//!             total: {before_tokens, after_tokens, saved_tokens,
//!             savings_percent}, before, after, before_tokens,
//!             after_tokens, rules_fired, sample, sample_source,
//!             warnings}` — token counts are whole-body estimates, so
//!             per-stage numbers sum to the total.
//!
//! Legacy contract still works: `{engine, config, sample}` with a
//! concrete engine (`rtk`, `lrc:extreme`, `off`, …) previews that one
//! engine only, in the same response shape with one stage entry.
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

/// Backend preview fixture. The old dashboard sample's tool result was
/// ~9 lines, far under RTK's default 120-line cap, so an RTK preview
/// always showed 0% / no difference. This fixture's tool output is
/// ~240 lines of command output (RTK caps it), followed by enough
/// later turns that LRC's recent-turns protection no longer covers
/// it, plus verbose user text for the standard engine — every stage
/// of a typical stack has something real to do, and a stage that
/// still saves 0 is saying something true about the settings.
pub fn preview_sample() -> String {
    let mut tool = String::from("$ cargo test --locked --all-features\n");
    for i in 1..=240 {
        tool.push_str(&format!(
            "test module_{:02}::case_{i:03} ... ok ({} assertions, {}ms)\n",
            i % 24,
            3 + (i % 17),
            4 + (i % 41)
        ));
    }
    tool.push_str("test result: ok. 240 passed; 0 failed; finished in 12.40s");
    format!(
        "[system] You are a careful coding assistant. Always explain your reasoning briefly, cite file paths, and never invent APIs that do not exist in the codebase.\n\n\
         [user] The dashboard feels slow and the providers page only covers half my screen. Can you look into it please? It would be really great if you could also check the compression settings while you are there, because I honestly do not understand half of the options and I would like to know what each one actually does before I change anything.\n\n\
         [assistant reasoning] The user is asking about two separate things. First, the providers page width: probably a max-width container somewhere in the CSS. Second, compression settings clarity. I should check the content max token, then look at how presets map to engines, then decide what to change. Let me start by running the test suite to get a baseline before touching anything.\n\n\
         [tool result] {tool}\n\n\
         [assistant] Baseline is green: all 240 tests pass. Now checking the stylesheet cap that limits the providers grid.\n\n\
         [user] Great, and what does the compression preset actually choose for tool descriptions?\n\n\
         [assistant] The balanced preset shortens tool descriptions but keeps every tool listed; extreme prunes descriptions of tools that have not been used yet.\n\n\
         [user] Thanks. Now fix both and show me a before/after example.\n\n\
         [assistant] Will do — raising the content cap first, then wiring the preview to the full stack.\n\n\
         [user] Perfect, go ahead."
    )
}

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

/// Parse a draft pipeline field: array of stage specs, one `a+b`
/// string, or explicit null/`[]` to clear. Strict — a preview of a
/// mistyped stack must error, not silently preview something else.
fn draft_pipeline(value: &Value, field: &str) -> Result<Vec<String>, String> {
    let raw: Vec<String> = match value {
        Value::Null => return Ok(Vec::new()),
        Value::String(text) => vec![text.clone()],
        Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("{field} entries must be stage strings"))
            })
            .collect::<Result<_, _>>()?,
        _ => return Err(format!("{field} must be an array of stage specs")),
    };
    let stages = crate::compression::parse_pipeline_list(&raw)
        .map_err(|e| format!("invalid {field}: {e}"))?;
    Ok(stages.iter().map(|stage| stage.spec.clone()).collect())
}

/// Apply the dashboard's config overrides onto a clone of the live
/// config. Unknown keys are ignored; known-but-invalid values error.
///
/// `stack = true` previews the current configured stack: the draft's
/// `enabled` / `default_mode` / `pipeline` / `auto_trigger_*` are
/// honoured exactly as a real request would resolve them (absent =
/// live value). `stack = false` is the legacy single-engine preview:
/// forced on, pipelines cleared, the named engine runs alone.
fn preview_config(
    base: &crate::compression::CompressionConfig,
    overrides: &Value,
    stack: bool,
) -> Result<crate::compression::CompressionConfig, String> {
    let mut c = base.clone();
    if !stack {
        c.enabled = true;
        c.pipeline.clear();
        c.auto_trigger_tokens = 0;
        c.auto_trigger_pipeline.clear();
    }
    // Dry-run: never write dump files for a preview.
    c.lrc_dump = false;
    let Some(obj) = overrides.as_object() else {
        return Ok(c);
    };
    if stack {
        if let Some(v) = obj.get("enabled").and_then(|v| v.as_bool()) {
            c.enabled = v;
        }
        for (key, slot, profile_slot) in [
            ("default_mode", &mut c.default_mode, &mut c.default_mode_profile),
            (
                "auto_trigger_mode",
                &mut c.auto_trigger_mode,
                &mut c.auto_trigger_mode_profile,
            ),
        ] {
            if let Some(v) = obj.get(key).and_then(|v| v.as_str()) {
                let parsed = crate::compression::CompressionMode::parse(v)
                    .ok_or_else(|| format!("unknown {key}: {v}"))?;
                *slot = parsed;
                *profile_slot =
                    crate::compression::CompressionMode::legacy_profile(v).map(str::to_string);
            }
        }
        if let Some(v) = obj.get("auto_trigger_tokens").and_then(|v| v.as_i64()) {
            c.auto_trigger_tokens = v;
        }
        if let Some(v) = obj.get("pipeline") {
            c.pipeline = draft_pipeline(v, "pipeline")?;
        }
        if let Some(v) = obj.get("auto_trigger_pipeline") {
            c.auto_trigger_pipeline = draft_pipeline(v, "auto_trigger_pipeline")?;
        }
        for (key, slot) in [
            ("compress_roles", &mut c.compress_roles),
            ("skip_rules", &mut c.skip_rules),
        ] {
            if let Some(items) = obj.get(key).and_then(|v| v.as_array()) {
                *slot = items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect();
            }
        }
    }
    if let Some(v) = obj.get("lrc_profile").and_then(|v| v.as_str()) {
        if crate::compression::lrc::Profile::parse(v).is_none() {
            return Err(format!("unknown lrc_profile: {v}"));
        }
        c.lrc_profile = v.to_string();
        if stack {
            // The draft has one preset selector; a saved `lrc:balanced`
            // stage must not pin the preview to the old preset when
            // the selector now says extreme.
            for list in [&mut c.pipeline, &mut c.auto_trigger_pipeline] {
                for spec in list.iter_mut() {
                    if spec.starts_with("lrc:") {
                        *spec = format!("lrc:{v}");
                    }
                }
            }
            if c.default_mode_profile.is_some() {
                c.default_mode_profile = Some(v.to_string());
            }
            if c.auto_trigger_mode_profile.is_some() {
                c.auto_trigger_mode_profile = Some(v.to_string());
            }
        }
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

fn savings_percent(before: i64, after: i64) -> f64 {
    if before > 0 {
        ((before - after) as f64 / before as f64 * 10000.0).round() / 100.0
    } else {
        0.0
    }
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
    // No engine named (or "stack"/"current"/"pipeline"/"default", or
    // `stack: true`) previews the current configured stack from the
    // settings draft. A concrete engine keeps the legacy
    // single-engine preview.
    let engine_raw = req
        .get("engine")
        .or_else(|| req.get("mode"))
        .and_then(|v| v.as_str())
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty());
    let stack = req.get("stack").and_then(|v| v.as_bool()).unwrap_or(false)
        || match engine_raw.as_deref() {
            None => true,
            Some("stack" | "current" | "pipeline" | "default") => true,
            Some(_) => false,
        };
    let engine = engine_raw.unwrap_or_else(|| "stack".to_string());
    if !stack
        && crate::compression::Stage::parse(&engine).is_err()
        && engine != "off"
    {
        return bad_request(format!("unknown engine: {engine}"));
    }
    let use_fixture = req.get("use_sample").and_then(|v| v.as_bool()).unwrap_or(false);
    let (before, messages, sample_source) = if use_fixture {
        let sample = preview_sample();
        let messages = sample_to_messages(&sample);
        (sample, messages, "backend-fixture")
    } else {
        match req.get("sample") {
            Some(Value::String(sample)) if !sample.trim().is_empty() => {
                if sample.len() > MAX_SAMPLE_BYTES {
                    return bad_request("sample too large".into());
                }
                (sample.clone(), sample_to_messages(sample), "request")
            }
            Some(Value::Array(messages)) if !messages.is_empty() => {
                let before = messages_to_sample(messages);
                if before.len() > MAX_SAMPLE_BYTES {
                    return bad_request("sample too large".into());
                }
                (before, messages.clone(), "request")
            }
            _ => match req.get("messages").and_then(|m| m.as_array()) {
                Some(messages) if !messages.is_empty() => {
                    let before = messages_to_sample(messages);
                    if before.len() > MAX_SAMPLE_BYTES {
                        return bad_request("sample too large".into());
                    }
                    (before, messages.clone(), "request")
                }
                // No usable sample: the backend fixture, whose long
                // tool output actually triggers RTK/LRC instead of
                // previewing a 0% no-op.
                _ => {
                    let sample = preview_sample();
                    let messages = sample_to_messages(&sample);
                    (sample, messages, "backend-fixture")
                }
            },
        }
    };
    let live = state
        .compression_config
        .read()
        .map(|c| c.clone())
        .unwrap_or_else(|_| state.config.compression.clone());
    let config = match preview_config(
        &live,
        req.get("config").unwrap_or(&Value::Null),
        stack,
    ) {
        Ok(c) => c,
        Err(e) => return bad_request(e),
    };
    let body = json!({"messages": messages});
    // Whole-body estimates, matching the per-stage reports, so stage
    // numbers sum to the total (message-only counts hid tool-call
    // savings and disagreed with the stage math).
    let before_tokens = crate::compression::estimate_body_tokens(&body);
    let applied = if stack {
        crate::compression::apply(&body, &config, None)
    } else {
        crate::compression::apply(&body, &config, Some(&engine))
    };
    let after_messages = applied
        .body
        .get("messages")
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default();
    let after = messages_to_sample(&after_messages);
    let after_tokens = applied
        .body_tokens
        .unwrap_or_else(|| crate::compression::estimate_body_tokens(&applied.body));
    let rules_fired: Vec<String> = applied
        .stats
        .as_ref()
        .map(|s| s.rules_applied.clone())
        .unwrap_or_default();
    let stages: Vec<Value> = applied
        .pipeline
        .iter()
        .map(|report| {
            json!({
                "stage": report.stage,
                "before_tokens": report.original_tokens,
                "after_tokens": report.compressed_tokens,
                "saved_tokens": report.original_tokens - report.compressed_tokens,
                "savings_percent": savings_percent(report.original_tokens, report.compressed_tokens),
                "skipped_idempotent": report.skipped_idempotent,
                "reverted": report.reverted,
            })
        })
        .collect();
    let pipeline: Vec<String> = applied
        .pipeline
        .iter()
        .map(|report| report.stage.clone())
        .collect();
    let mut warnings: Vec<String> = Vec::new();
    if stack && !config.enabled {
        warnings.push(
            "compression is off in this draft, so no stage runs — turn it on to preview the stack"
                .to_string(),
        );
    } else if applied.pipeline.is_empty() {
        warnings.push(
            "no compression stage is configured in this draft (mode off), so nothing changes"
                .to_string(),
        );
    }
    for report in &applied.pipeline {
        if report.original_tokens == report.compressed_tokens && !report.skipped_idempotent {
            warnings.push(if report.stage == "rtk" {
                format!(
                    "rtk made no change on this sample — it only caps tool results over {} lines (rtk_max_lines)",
                    config.rtk_max_lines
                )
            } else {
                format!("{} made no change on this sample", report.stage)
            });
        }
    }
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({
            "mode": if stack { "stack" } else { "single" },
            "engine": if stack {
                if pipeline.is_empty() { "off".to_string() } else { pipeline.join("+") }
            } else {
                engine.clone()
            },
            "pipeline": pipeline,
            "source": applied.source.as_str(),
            "stages": stages,
            "total": {
                "before_tokens": before_tokens,
                "after_tokens": after_tokens,
                "saved_tokens": before_tokens - after_tokens,
                "savings_percent": savings_percent(before_tokens, after_tokens),
            },
            "before": before,
            "after": after,
            "before_tokens": before_tokens,
            "after_tokens": after_tokens,
            "rules_fired": rules_fired,
            "sample": before,
            "sample_source": sample_source,
            "warnings": warnings,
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
        let config = preview_config(&base, &json!({"lrc_profile": "extreme"}), false).unwrap();
        assert!(config.enabled);
        assert!(!config.lrc_dump, "preview must never write dump files");
        assert_eq!(config.lrc_profile, "extreme");
        assert!(preview_config(&base, &json!({"caveman_intensity": "ultra"}), false).is_err());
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
            false,
        )
        .unwrap();
        assert_eq!(config.lrc_schema_mode, None);
        assert_eq!(config.lrc_recent_turns, None);
        assert_eq!(config.lrc_retire_args, None);
        // Absent keys keep the stored override.
        let config = preview_config(&base, &json!({}), false).unwrap();
        assert_eq!(config.lrc_schema_mode.as_deref(), Some("prune"));
        assert_eq!(config.lrc_recent_turns, Some(9));
    }
    #[test]
    fn fixture_sample_actually_triggers_rtk() {
        // Regression: the old dashboard sample's ~9-line tool result
        // was under RTK's 120-line cap, so preview showed 0%.
        let sample = preview_sample();
        let messages = sample_to_messages(&sample);
        let tool = messages
            .iter()
            .find(|m| m["role"] == "tool")
            .expect("fixture has a tool result");
        assert!(
            tool["content"].as_str().unwrap().lines().count() > 200,
            "fixture tool output must exceed the default rtk cap"
        );
        let base = crate::compression::CompressionConfig::default();
        let config = preview_config(
            &base,
            &json!({"enabled": true, "pipeline": ["rtk"]}),
            true,
        )
        .unwrap();
        let body = json!({"messages": messages});
        let applied = crate::compression::apply(&body, &config, None);
        assert_eq!(applied.pipeline.len(), 1);
        assert!(
            applied.pipeline[0].compressed_tokens < applied.pipeline[0].original_tokens,
            "rtk stage must save tokens on the fixture: {:?}",
            applied.pipeline[0]
        );
    }

    #[test]
    fn stack_preview_runs_draft_pipeline_in_order_with_draft_preset() {
        let mut base = crate::compression::CompressionConfig::default();
        base.enabled = true;
        base.pipeline = vec!["lrc:balanced".into()];
        // Draft reorders/adds stages and moves the preset selector:
        // the preview must run rtk then lrc:extreme, not the saved
        // single balanced stage.
        let config = preview_config(
            &base,
            &json!({
                "enabled": true,
                "pipeline": ["rtk", "lrc:balanced"],
                "lrc_profile": "extreme",
            }),
            true,
        )
        .unwrap();
        assert_eq!(config.pipeline, vec!["rtk", "lrc:extreme"]);
        let body = json!({"messages": sample_to_messages(&preview_sample())});
        let applied = crate::compression::apply(&body, &config, None);
        let specs: Vec<&str> = applied
            .pipeline
            .iter()
            .map(|r| r.stage.as_str())
            .collect();
        assert_eq!(specs, vec!["rtk", "lrc:extreme"]);
        // Per-stage numbers chain: each stage starts where the last ended.
        assert_eq!(
            applied.pipeline[1].original_tokens,
            applied.pipeline[0].compressed_tokens
        );
        assert!(
            applied.pipeline.last().unwrap().compressed_tokens
                < applied.pipeline[0].original_tokens,
            "stack must save tokens overall on the fixture"
        );
    }

    #[test]
    fn stack_preview_honours_off_draft_and_cleared_pipeline() {
        let mut base = crate::compression::CompressionConfig::default();
        base.enabled = true;
        base.pipeline = vec!["rtk".into(), "lrc:balanced".into()];
        // Explicit empty pipeline = single default_mode stage.
        let config = preview_config(
            &base,
            &json!({"enabled": true, "pipeline": [], "default_mode": "rtk"}),
            true,
        )
        .unwrap();
        assert!(config.pipeline.is_empty());
        let body = json!({"messages": sample_to_messages(&preview_sample())});
        let applied = crate::compression::apply(&body, &config, None);
        assert_eq!(applied.pipeline.len(), 1);
        assert_eq!(applied.pipeline[0].stage, "rtk");
        // Off draft runs nothing, honestly.
        let config = preview_config(&base, &json!({"enabled": false}), true).unwrap();
        let applied = crate::compression::apply(&body, &config, None);
        assert!(applied.pipeline.is_empty());
        // Mistyped stack errors instead of previewing something else.
        assert!(preview_config(
            &base,
            &json!({"pipeline": ["rtk", "nope"]}),
            true
        )
        .is_err());
        assert!(preview_config(&base, &json!({"default_mode": "nope"}), true).is_err());
    }
}
