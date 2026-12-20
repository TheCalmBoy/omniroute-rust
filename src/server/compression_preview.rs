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
         [user] The report page takes a long time to load and the table only covers half of the window. Can you look into it please? It would be really great if you could also check the export options while you are there, because I honestly do not understand half of the choices and I would like to know what each one actually does before I change anything.\n\n\
         [assistant reasoning] The user is asking about two separate things. First, the report page width: probably a max-width container somewhere in the CSS. Second, the export options. I should check the layout cap, then look at how the options map to formats, then decide what to change. Let me start by running the test suite to get a baseline before touching anything.\n\n\
         [tool result] {tool}\n\n\
         [assistant] Baseline is green: all 240 tests pass. Now checking the stylesheet cap that limits the report table.\n\n\
         [user] Great, and what does the export option actually choose for the file format?\n\n\
         [assistant] The summary option keeps every column but shortens long text fields; the full option includes the complete notes for each row.\n\n\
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
    // `[assistant reasoning]` is a reasoning field, not assistant
    // prose: LRC trims `reasoning_content`, so parsing it as plain
    // content made reasoning trim un-previewable and the sample's
    // reasoning sections untouchable under every profile.
    let mut reasoning = false;
    let mut buf = String::new();
    let flush = |messages: &mut Vec<Value>, role: &str, reasoning: bool, buf: &mut String| {
        let text = buf.trim().to_string();
        if !text.is_empty() {
            if reasoning {
                messages.push(json!({"role": "assistant", "content": "", "reasoning_content": text}));
            } else {
                messages.push(json!({"role": role, "content": text}));
            }
        }
        buf.clear();
    };
    for line in sample.lines() {
        let marker = [
            ("[system]", "system", false),
            ("[user]", "user", false),
            ("[assistant reasoning]", "assistant", true),
            ("[assistant]", "assistant", false),
            ("[tool result]", "tool", false),
            ("[tool]", "tool", false),
        ]
        .into_iter()
        .find(|(prefix, _, _)| line.starts_with(prefix));
        match marker {
            Some((prefix, next_role, next_reasoning)) => {
                flush(&mut messages, &role, reasoning, &mut buf);
                role = next_role.to_string();
                reasoning = next_reasoning;
                buf.push_str(line[prefix.len()..].trim_start());
                buf.push('\n');
            }
            None => {
                buf.push_str(line);
                buf.push('\n');
            }
        }
    }
    flush(&mut messages, &role, reasoning, &mut buf);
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
            // Reasoning lives outside `content` too; render it under
            // its own marker so a trimmed/elided reasoning field is
            // visible in the after pane, not silently missing.
            let reasoning = m
                .get("reasoning_content")
                .or_else(|| m.get("reasoning"))
                .and_then(|r| r.as_str())
                .unwrap_or("");
            let mut text = if !reasoning.is_empty() && content.trim().is_empty() {
                format!("[assistant reasoning] {reasoning}")
            } else if !reasoning.is_empty() {
                format!("[assistant reasoning] {reasoning}\n\n[{label}] {content}")
            } else {
                format!("[{label}] {content}")
            };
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
        // Known-but-mistyped values error instead of silently
        // previewing the live value: a preview that ignores the
        // draft it was given is worse than no preview.
        if let Some(v) = obj.get("enabled") {
            c.enabled = v
                .as_bool()
                .ok_or_else(|| "enabled must be a boolean".to_string())?;
        }
        for (key, slot, profile_slot) in [
            ("default_mode", &mut c.default_mode, &mut c.default_mode_profile),
            (
                "auto_trigger_mode",
                &mut c.auto_trigger_mode,
                &mut c.auto_trigger_mode_profile,
            ),
        ] {
            if let Some(raw) = obj.get(key) {
                let v = raw
                    .as_str()
                    .ok_or_else(|| format!("{key} must be a string"))?;
                let parsed = crate::compression::CompressionMode::parse(v)
                    .ok_or_else(|| format!("unknown {key}: {v}"))?;
                *slot = parsed;
                *profile_slot =
                    crate::compression::CompressionMode::legacy_profile(v).map(str::to_string);
            }
        }
        if let Some(raw) = obj.get("auto_trigger_tokens") {
            let v = raw
                .as_i64()
                .ok_or_else(|| "auto_trigger_tokens must be an integer".to_string())?;
            if !(0..=10_000_000).contains(&v) {
                return Err("auto_trigger_tokens must be between 0 and 10000000".into());
            }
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
                let v = v
                    .as_str()
                    .ok_or_else(|| format!("{key} must be a string or null"))?;
                let valid = v == "preset"
                    || match key {
                        "lrc_schema" => {
                            crate::compression::lrc::schema::SchemaMode::parse(v).is_some()
                        }
                        "lrc_reasoning" => {
                            crate::compression::lrc::TrimReasoning::parse(v).is_some()
                        }
                        _ => crate::compression::lrc::filter::FilterMode::parse(v).is_some(),
                    };
                if !valid {
                    return Err(format!("unknown {key}: {v}"));
                }
                *slot = if v == "preset" {
                    None
                } else {
                    Some(v.to_string())
                };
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
                *slot = Some(
                    v.as_bool()
                        .ok_or_else(|| format!("{key} must be a boolean or null"))?,
                );
            }
            None => {}
        }
    }
    for (key, slot, max) in [
        ("lrc_args_min_tokens", &mut c.lrc_args_min_tokens, 4_096i64),
        ("lrc_text_min_tokens", &mut c.lrc_text_min_tokens, 8_192i64),
    ] {
        match obj.get(key) {
            Some(Value::Null) => *slot = None,
            Some(v) => {
                let v = v
                    .as_i64()
                    .ok_or_else(|| format!("{key} must be an integer or null"))?;
                if !(0..=max).contains(&v) {
                    return Err(format!("{key} must be between 0 and {max}"));
                }
                *slot = Some(v);
            }
            None => {}
        }
    }
    for (key, slot, max) in [
        ("lrc_recent_turns", &mut c.lrc_recent_turns, 50u64),
        ("lrc_head_lines", &mut c.lrc_head_lines, 500u64),
        ("lrc_tail_lines", &mut c.lrc_tail_lines, 500u64),
    ] {
        match obj.get(key) {
            Some(Value::Null) => *slot = None,
            Some(v) => {
                let v = v
                    .as_u64()
                    .ok_or_else(|| format!("{key} must be an integer or null"))?;
                if v > max {
                    return Err(format!("{key} must be between 0 and {max}"));
                }
                *slot = Some(v as usize);
            }
            None => {}
        }
    }
    if let Some(raw) = obj.get("rtk_max_lines") {
        let v = raw
            .as_u64()
            .ok_or_else(|| "rtk_max_lines must be an integer".to_string())?;
        if !(10..=5_000).contains(&v) {
            return Err("rtk_max_lines must be between 10 and 5000".into());
        }
        c.rtk_max_lines = v as usize;
    }
    if let Some(raw) = obj.get("min_message_length") {
        let v = raw
            .as_u64()
            .ok_or_else(|| "min_message_length must be an integer".to_string())?;
        if v > 1_000_000 {
            return Err("min_message_length must be at most 1000000".into());
        }
        c.min_message_length = v as usize;
    }
    if let Some(raw) = obj.get("preserve_system_prompt") {
        c.preserve_system_prompt = raw
            .as_bool()
            .ok_or_else(|| "preserve_system_prompt must be a boolean".to_string())?;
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

/// Why an LRC stage saved 0 on this sample, in plain words with the
/// actual gates and this sample's numbers. A bare "made no change"
/// reads as "compression is broken" when the truth is usually that
/// everything shrinkable sits under a threshold: the newest turns
/// are verbatim, small tool results are left alone, and balanced
/// never touches prose.
fn lrc_no_change_warning(
    messages: &[Value],
    config: &crate::compression::CompressionConfig,
    stage: &str,
) -> String {
    let profile = stage
        .strip_prefix("lrc:")
        .and_then(crate::compression::lrc::Profile::parse);
    let cfg = config.lrc_config_with_profile(profile);
    fn role<'a>(m: &'a Value) -> &'a str {
        m.get("role").and_then(|r| r.as_str()).unwrap_or("")
    }
    let assistant_turns = messages.iter().filter(|m| role(m) == "assistant").count();
    // Same verbatim window as the engine: from the N-th-last
    // assistant message onwards nothing is touched.
    let recent_start = if cfg.recent_turns == 0 {
        0
    } else {
        let mut turns = 0usize;
        let mut start = messages.len();
        for (i, m) in messages.iter().enumerate().rev() {
            if role(m) == "assistant" {
                turns += 1;
                if turns >= cfg.recent_turns {
                    start = i;
                    break;
                }
            }
        }
        start
    };
    let old = &messages[..recent_start];
    let old_tool_texts: Vec<&str> = old
        .iter()
        .filter(|m| matches!(role(m), "tool" | "function"))
        .filter_map(|m| m.get("content").and_then(|c| c.as_str()))
        .collect();
    let largest_old_tool_tokens = old_tool_texts
        .iter()
        .map(|t| (t.chars().count() / 4) as i64)
        .max()
        .unwrap_or(0);
    let mut seen = std::collections::HashSet::new();
    let duplicate_old_results = old_tool_texts
        .iter()
        .filter(|t| !seen.insert(**t))
        .count();
    let old_reasoning = old
        .iter()
        .filter(|m| {
            m.get("reasoning_content")
                .or_else(|| m.get("reasoning"))
                .and_then(|r| r.as_str())
                .is_some_and(|r| !r.trim().is_empty())
        })
        .count();
    let has_tool_calls = messages
        .iter()
        .any(|m| m.get("tool_calls").and_then(|c| c.as_array()).is_some_and(|c| !c.is_empty()));

    let mut reasons: Vec<String> = Vec::new();
    if assistant_turns <= cfg.recent_turns {
        reasons.push(format!(
            "the whole sample is inside the newest {} assistant turns, which are kept verbatim",
            cfg.recent_turns
        ));
    } else {
        if old_tool_texts.is_empty() {
            reasons.push("there is no tool output older than the verbatim window".to_string());
        } else if largest_old_tool_tokens < cfg.filter.min_block_tokens
            && duplicate_old_results == 0
        {
            reasons.push(format!(
                "old tool results are all under the ~{}-token filter minimum (largest ~{} tokens) with no exact duplicates over {} chars to dedupe",
                cfg.filter.min_block_tokens,
                largest_old_tool_tokens,
                crate::compression::lrc::DEDUPE_MIN_CHARS
            ));
        }
        if old_reasoning == 0 {
            reasons.push("there is no old reasoning to trim".to_string());
        }
    }
    if !cfg.dedupe_results {
        reasons.push("duplicate-result removal is off in these settings".to_string());
    }
    if !cfg.trim_assistant_text {
        reasons.push(format!(
            "{} leaves assistant prose and user text verbatim",
            stage
        ));
    }
    if !has_tool_calls {
        reasons.push(
            "the sample has no tool definitions or tool-call arguments to shrink".to_string(),
        );
    }
    format!(
        "{stage} made no change on this sample: {}. Load the gateway sample or paste a longer conversation with older tool output to see it work.",
        reasons.join("; ")
    )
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
            } else if report.stage.starts_with("lrc") {
                lrc_no_change_warning(&messages, &config, &report.stage)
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
    fn preview_config_rejects_mistyped_and_out_of_range_draft_values() {
        let base = crate::compression::CompressionConfig::default();
        for bad in [
            json!({"enabled": "yes"}),
            json!({"default_mode": 3}),
            json!({"auto_trigger_tokens": -5}),
            json!({"auto_trigger_tokens": "5000"}),
            json!({"rtk_max_lines": 5}),
            json!({"min_message_length": 2000000}),
            json!({"lrc_schema": "banana"}),
            json!({"lrc_retire_args": "yes"}),
            json!({"lrc_recent_turns": 999}),
            json!({"preserve_system_prompt": 1}),
        ] {
            assert!(
                preview_config(&base, &bad, true).is_err(),
                "draft {bad} must error, not silently preview the live value"
            );
        }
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
    fn reasoning_marker_parses_as_reasoning_field() {
        // Regression: [assistant reasoning] used to become plain
        // assistant content, which LRC reasoning trim never touches.
        let sample = "[user] hi\n\n[assistant reasoning] thinking hard about it\n\n[assistant] done";
        let messages = sample_to_messages(sample);
        assert_eq!(messages[1]["reasoning_content"], "thinking hard about it");
        assert_eq!(messages[1]["content"], "");
        let rendered = messages_to_sample(&messages);
        assert!(rendered.contains("[assistant reasoning] thinking hard about it"), "{rendered}");
    }

    #[test]
    fn repeated_short_sample_saves_under_balanced() {
        // Regression (Pedro's screenshot): the dashboard sample pasted
        // repeatedly showed ~31,846 tokens and lrc:balanced saved 0 —
        // tool results sat under the dedupe/filter gates and reasoning
        // was plain content. Repeated content must now save.
        let block = "[user] The dashboard feels slow, can you look into it please?\n\n\
            [assistant reasoning] Probably a max-width container in the CSS. I should check the content cap, then how presets map to engines, then decide what to change before touching anything at all.\n\n\
            [tool result] $ grep -rn max-width src/dashboard/ui.css\nsrc/dashboard/ui.css:67:  --ui-content-max: 1120px;\nsrc/dashboard/ui.css:92:  max-width: var(--ui-content-max);\n$ npm test\nPASS src/providers.test.js (14 tests)\nPASS src/compression.test.js (22 tests)\nTests: 36 passed, 36 total\n\n\
            [assistant] Found it: every page is capped at 1120px.\n\n";
        let sample = block.repeat(12);
        let base = crate::compression::CompressionConfig::default();
        let config = preview_config(
            &base,
            &json!({"enabled": true, "pipeline": ["lrc:balanced"]}),
            true,
        )
        .unwrap();
        let body = json!({"messages": sample_to_messages(&sample)});
        let applied = crate::compression::apply(&body, &config, None);
        assert_eq!(applied.pipeline.len(), 1);
        assert!(
            applied.pipeline[0].compressed_tokens < applied.pipeline[0].original_tokens,
            "repeated sample must save under balanced: {:?}",
            applied.pipeline[0]
        );
    }

    #[test]
    fn lrc_no_change_warning_names_the_gates() {
        let base = crate::compression::CompressionConfig::default();
        // Short sample: everything inside the verbatim window.
        let short = sample_to_messages("[user] hi\n\n[assistant] hello\n\n[user] thanks");
        let warning = lrc_no_change_warning(&short, &base, "lrc:balanced");
        assert!(warning.contains("newest 3 assistant turns"), "{warning}");
        assert!(warning.contains("leaves assistant prose"), "{warning}");
        // Old but tiny tool output: filter minimum is the reason.
        let mut sample = String::from("[user] go\n\n[assistant] running\n\n[tool result] ok: 3 passed\n");
        for _ in 0..5 {
            sample.push_str("\n\n[user] go\n\n[assistant] ok");
        }
        let messages = sample_to_messages(&sample);
        let warning = lrc_no_change_warning(&messages, &base, "lrc:balanced");
        assert!(warning.contains("filter minimum"), "{warning}");
        assert!(warning.contains("gateway sample"), "{warning}");
    }

    #[test]
    fn fixture_sample_actually_triggers_rtk() {
        // Regression: the old dashboard sample's ~9-line tool result
        // was under RTK's 120-line cap, so preview showed 0%.
        let sample = preview_sample();
        for personal in ["dashboard feels slow", "providers page", "compression settings"] {
            assert!(!sample.contains(personal), "fixture must stay generic: {personal}");
        }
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
        // The fixture is now the dashboard's default sample, so the
        // default profile alone must demonstrate savings too.
        let config = preview_config(
            &base,
            &json!({"enabled": true, "pipeline": ["lrc:balanced"]}),
            true,
        )
        .unwrap();
        let applied = crate::compression::apply(&body, &config, None);
        assert!(
            applied.pipeline[0].compressed_tokens < applied.pipeline[0].original_tokens,
            "lrc:balanced must save tokens on the fixture: {:?}",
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
