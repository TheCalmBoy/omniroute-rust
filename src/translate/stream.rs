//! Stateful streaming translation between openai chat chunks and anthropic
//! SSE events (parity: `open-sse/translator/response/claude-to-openai.ts` and
//! the reverse direction).

use crate::sse::SseEvent;
use crate::translate::gemini::openai_chunk;
use crate::translate::openai_claude::{claude_stop_to_finish_reason, finish_reason_to_claude_stop};
use serde_json::{json, Value};

// ---------- openai chunks → claude SSE events ----------

/// Stateful converter: feed openai `chat.completion.chunk` values, receive
/// anthropic SSE `(event_name, data_value)` frames.
#[derive(Default, Debug)]
pub struct OpenaiToClaudeStream {
    started: bool,
    reasoning_started: bool,
    reasoning_closed: bool,
    reasoning_index: i64,
    has_text_block: bool,
    text_closed: bool,
    text_index: i64,
    block_count: i64,
    tool_blocks: std::collections::HashMap<i64, i64>,
    /// Set when distinct tool indices exceed the retention cap.
    pub overflowed: bool,
    finished: bool,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
    pending_signature: Option<String>,
}

impl OpenaiToClaudeStream {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn translate(&mut self, chunk: &Value, end_stream: bool) -> Vec<(String, Value)> {
        let mut out: Vec<(String, Value)> = Vec::new();
        // Usage first: a Claude upstream's message_start usage rides the
        // first canonical chunk, and re-emitting it as zeros lost the
        // cache split Anthropic clients bill from.
        self.absorb_usage(chunk);
        if self.finished {
            // A finish_reason on a non-terminal chunk (mock-shaped
            // Gemini) already closed the message; emitting further
            // blocks/message_stop frames corrupts the Anthropic stream.
            return out;
        }
        if !self.started {
            self.started = true;
            let id = chunk
                .get("id")
                .and_then(|i| i.as_str())
                .unwrap_or("chatcmpl-omniroute");
            let msg_id = format!("msg_{}", id.trim_start_matches("chatcmpl-"));
            let model = chunk.get("model").cloned().unwrap_or(json!("unknown"));
            out.push((
                "message_start".into(),
                json!({
                    "type": "message_start",
                    "message": {
                        "id": msg_id, "type": "message", "role": "assistant",
                        "model": model, "content": [], "stop_reason": Value::Null,
                        "stop_sequence": Value::Null,
                        "usage": self.claude_usage()
                    }
                }),
            ));
            out.push(("ping".into(), json!({"type": "ping"})));
        }

        if let Some(choice) = chunk.pointer("/choices/0") {
            let delta = choice.get("delta").cloned().unwrap_or(json!({}));
            if delta.get("content").and_then(|c| c.as_str()).is_some_and(|t| !t.is_empty())
                || delta.get("tool_calls").is_some()
            {
                self.close_reasoning(&mut out);
            }
            if delta.get("tool_calls").is_some() {
                self.close_text(&mut out);
            }
            if let Some(reasoning) = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty())
            {
                let idx = if self.reasoning_started {
                    self.reasoning_index
                } else if self.has_text_block {
                    let idx = self.block_count.max(1);
                    self.block_count = idx + 1;
                    idx
                } else {
                    self.block_count = self.block_count.max(1);
                    0
                };
                if !self.reasoning_started {
                    self.reasoning_started = true;
                    self.reasoning_index = idx;
                    self.reasoning_closed = false;
                    out.push((
                        "content_block_start".into(),
                        json!({"type": "content_block_start", "index": idx,
                               "content_block": {"type": "thinking", "thinking": ""}}),
                    ));
                }
                out.push((
                    "content_block_delta".into(),
                    json!({"type": "content_block_delta", "index": idx,
                           "delta": {"type": "thinking_delta", "thinking": reasoning}}),
                ));
            }
            if let Some(text) = delta
                .get("content")
                .and_then(|c| c.as_str())
                .filter(|t| !t.is_empty())
                .or_else(|| delta.get("refusal").and_then(|c| c.as_str()))
            {
                if !text.is_empty() {
                    let idx = if self.has_text_block {
                        self.text_index
                    } else {
                        self.block_count
                    };
                    if !self.has_text_block {
                        self.has_text_block = true;
                        self.text_index = idx;
                        self.block_count = self.block_count.max(idx + 1);
                        out.push((
                            "content_block_start".into(),
                            json!({"type": "content_block_start", "index": idx,
                                   "content_block": {"type": "text", "text": ""}}),
                        ));
                    }
                    out.push((
                        "content_block_delta".into(),
                        json!({"type": "content_block_delta", "index": idx,
                               "delta": {"type": "text_delta", "text": text}}),
                    ));
                }
            }
            if let Some(sig) = delta
                .get("signature")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
            {
                if self.reasoning_started && !self.reasoning_closed {
                    out.push((
                        "content_block_delta".into(),
                        json!({"type": "content_block_delta", "index": self.reasoning_index,
                               "delta": {"type": "signature_delta", "signature": sig}}),
                    ));
                } else if !self.reasoning_started {
                    // Signature rode the upstream block_start, before any
                    // thinking text opened the block here: hold it for
                    // the block close instead of dropping it.
                    self.pending_signature = Some(sig.to_string());
                }
            }
            if let Some(citations) = delta.get("annotations").or_else(|| delta.get("citations")) {
                if self.has_text_block && !self.text_closed {
                    let items: Vec<Value> = match citations {
                        Value::Array(a) => a.clone(),
                        other => vec![other.clone()],
                    };
                    for citation in items {
                        out.push((
                            "content_block_delta".into(),
                            json!({"type": "content_block_delta", "index": self.text_index,
                                   "delta": {"type": "citations_delta", "citation": citation}}),
                        ));
                    }
                }
            }
            if let Some(tcs) = delta.get("tool_calls").and_then(|t| t.as_array()) {
                for tc in tcs {
                    let tidx = tc.get("index").and_then(|i| i.as_i64()).unwrap_or(0);
                    if !self.tool_blocks.contains_key(&tidx)
                        && self.tool_blocks.len() >= crate::translate::responses::MAX_STREAM_TOOLS
                    {
                        self.overflowed = true;
                        continue;
                    }
                    let block_idx = match self.tool_blocks.get(&tidx) {
                        Some(b) => *b,
                        None => {
                            // next free block index (text block = 0 if present)
                            let idx = if self.has_text_block {
                                let free = self.block_count.max(1);
                                self.block_count = free + 1;
                                free
                            } else {
                                let free = self.block_count;
                                self.block_count += 1;
                                free
                            };
                            let name = tc.pointer("/function/name").cloned().unwrap_or(json!(""));
                            // Anthropic accepts `[a-zA-Z0-9_-]` in `tool_use.id` only
                            // (`createToolCallEntry`, response/openai-to-claude.ts:217-219).
                            // Sanitising also replaces the shared `toolu_0` fallback: two
                            // id-less calls in one turn used to collide on that value.
                            let id = json!(crate::translate::schema_guard::sanitize_tool_id(
                                tc.get("id").and_then(|i| i.as_str())
                            ));
                            out.push((
                                "content_block_start".into(),
                                json!({"type": "content_block_start", "index": idx,
                                       "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}}}),
                            ));
                            self.tool_blocks.insert(tidx, idx);
                            idx
                        }
                    };
                    if let Some(args) = tc.pointer("/function/arguments").and_then(|a| a.as_str()) {
                        if !args.is_empty() {
                            out.push((
                                "content_block_delta".into(),
                                json!({"type": "content_block_delta", "index": block_idx,
                                       "delta": {"type": "input_json_delta", "partial_json": args}}),
                            ));
                        }
                    }
                }
            }
            if let Some(finish) = choice.get("finish_reason").and_then(|f| f.as_str()) {
                self.close_blocks(&mut out);
                let stop = finish_reason_to_claude_stop(finish);
                let stop_sequence = choice
                    .get("stop_sequence")
                    .or_else(|| delta.get("stop_sequence"))
                    .cloned()
                    .unwrap_or(Value::Null);
                out.push((
                    "message_delta".into(),
                    json!({"type": "message_delta",
                           "delta": {"stop_reason": stop, "stop_sequence": stop_sequence},
                           "usage": self.claude_usage()}),
                ));
                out.push(("message_stop".into(), json!({"type": "message_stop"})));
                self.finished = true;
            }
        }

        if end_stream && !self.finished {
            self.close_blocks(&mut out);
            out.push((
                "message_delta".into(),
                json!({"type": "message_delta",
                       "delta": {"stop_reason": "end_turn", "stop_sequence": Value::Null},
                       "usage": self.claude_usage()}),
            ));
            out.push(("message_stop".into(), json!({"type": "message_stop"})));
            self.finished = true;
        }
        out
    }

    fn absorb_usage(&mut self, chunk: &Value) {
        let Some(u) = chunk.get("usage") else { return };
        if let Some(v) = u.get("prompt_tokens").and_then(|v| v.as_i64()) {
            let read = u
                .pointer("/prompt_tokens_details/cached_tokens")
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
                .max(0);
            let write = u
                .pointer("/prompt_tokens_details/cache_creation_tokens")
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
                .max(0);
            // Anthropic input_tokens is the fresh leg only; cache
            // read/write ride beside it, never summed into it.
            if u.get("prompt_tokens_details").is_some() {
                self.cache_read_tokens = read;
                self.cache_write_tokens = write;
            }
            self.input_tokens = (v - self.cache_read_tokens - self.cache_write_tokens).max(0);
        }
        if let Some(v) = u.get("completion_tokens").and_then(|v| v.as_i64()) {
            self.output_tokens = v;
        }
    }

    fn claude_usage(&self) -> Value {
        let mut usage = json!({
            "input_tokens": self.input_tokens,
            "output_tokens": self.output_tokens,
        });
        if self.cache_read_tokens > 0 {
            usage["cache_read_input_tokens"] = json!(self.cache_read_tokens);
        }
        if self.cache_write_tokens > 0 {
            usage["cache_creation_input_tokens"] = json!(self.cache_write_tokens);
        }
        usage
    }

    fn close_reasoning(&mut self, out: &mut Vec<(String, Value)>) {
        if self.reasoning_started && !self.reasoning_closed {
            if let Some(sig) = self.pending_signature.take() {
                out.push((
                    "content_block_delta".into(),
                    json!({"type": "content_block_delta", "index": self.reasoning_index,
                           "delta": {"type": "signature_delta", "signature": sig}}),
                ));
            }
            out.push((
                "content_block_stop".into(),
                json!({"type": "content_block_stop", "index": self.reasoning_index}),
            ));
            self.reasoning_closed = true;
        }
    }

    fn close_text(&mut self, out: &mut Vec<(String, Value)>) {
        if self.has_text_block && !self.text_closed {
            out.push((
                "content_block_stop".into(),
                json!({"type": "content_block_stop", "index": self.text_index}),
            ));
            self.text_closed = true;
        }
    }

    fn close_blocks(&mut self, out: &mut Vec<(String, Value)>) {
        self.close_reasoning(out);
        self.close_text(out);
        let mut idxs: Vec<i64> = self.tool_blocks.values().copied().collect();
        idxs.sort();
        for bidx in idxs {
            out.push((
                "content_block_stop".into(),
                json!({"type": "content_block_stop", "index": bidx}),
            ));
        }
    }
}

// ---------- claude SSE events → openai chunks ----------

#[derive(Default, Debug)]
pub struct ClaudeToOpenaiStream {
    chunk_id: String,
    created: i64,
    model: String,
    block_type: std::collections::HashMap<i64, String>,
    tool_idx_by_block: std::collections::HashMap<i64, i64>,
    /// block index → (tool_use id, tool name), read from `content_block_start`.
    /// Without them the OpenAI client receives tool_calls with no id and no
    /// name — the arguments arrive but the call is unidentifiable.
    tool_meta: std::collections::HashMap<i64, (String, String)>,
    next_tool_idx: i64,
    /// Set when distinct content blocks exceed the retention cap.
    pub overflowed: bool,
    finish: Option<String>,
    stop_sequence: Option<Value>,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
}

impl ClaudeToOpenaiStream {
    pub fn new() -> Self {
        Self {
            created: crate::translate::responses::now_unix(),
            ..Self::default()
        }
    }

    /// Feed one anthropic SSE event → openai chunk values (empty for no-ops).
    pub fn translate(&mut self, ev: &SseEvent) -> Vec<Value> {
        let Ok(data) = serde_json::from_str::<Value>(&ev.data) else {
            return Vec::new();
        };
        let t = data.get("type").and_then(|x| x.as_str()).unwrap_or("");
        match t {
            "message_start" => {
                self.chunk_id = data
                    .pointer("/message/id")
                    .and_then(|i| i.as_str())
                    .unwrap_or("msg_omniroute")
                    .to_string();
                self.model = data
                    .pointer("/message/model")
                    .and_then(|m| m.as_str())
                    .unwrap_or("claude")
                    .to_string();
                self.input_tokens = data
                    .pointer("/message/usage/input_tokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                self.cache_read_tokens = data
                    .pointer("/message/usage/cache_read_input_tokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                self.cache_write_tokens = data
                    .pointer("/message/usage/cache_creation_input_tokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                self.output_tokens = data
                    .pointer("/message/usage/output_tokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                let cid = self.cid();
                let mut chunk = openai_chunk(
                    &cid,
                    self.created,
                    &self.model,
                    json!({"role": "assistant", "content": ""}),
                    None,
                );
                chunk["usage"] = self.openai_usage();
                vec![chunk]
            }
            "content_block_start" => {
                let idx = data.get("index").and_then(|i| i.as_i64()).unwrap_or(0);
                if !self.block_type.contains_key(&idx)
                    && self.block_type.len() >= crate::translate::responses::MAX_STREAM_TOOLS
                {
                    self.overflowed = true;
                    return Vec::new();
                }
                let btype = data
                    .pointer("/content_block/type")
                    .and_then(|x| x.as_str())
                    .unwrap_or("text")
                    .to_string();
                if btype == "tool_use" {
                    let tool_idx = self.next_tool_idx;
                    self.next_tool_idx += 1;
                    self.tool_idx_by_block.insert(idx, tool_idx);
                    // OpenAI's streaming contract puts the id and the name on
                    // the FIRST chunk of a tool call and the arguments on the
                    // following ones. Emitting only the index left the client
                    // with tool_calls it could not identify.
                    let id = data
                        .pointer("/content_block/id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let name = data
                        .pointer("/content_block/name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    self.tool_meta.insert(idx, (id.clone(), name.clone()));
                    self.block_type.insert(idx, btype);
                    let cid = self.cid();
                    return vec![openai_chunk(
                        &cid,
                        self.created,
                        &self.model,
                        json!({"tool_calls": [{
                            "index": tool_idx,
                            "id": id,
                            "type": "function",
                            "function": {"name": name, "arguments": ""}
                        }]}),
                        None,
                    )];
                }
                let signature = data
                    .pointer("/content_block/signature")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.is_empty())
                    .map(str::to_string);
                self.block_type.insert(idx, btype);
                match signature {
                    Some(sig) => vec![openai_chunk(
                        &self.cid(),
                        self.created,
                        &self.model,
                        json!({"signature": sig}),
                        None,
                    )],
                    None => Vec::new(),
                }
            }
            "content_block_delta" => {
                let idx = data.get("index").and_then(|i| i.as_i64()).unwrap_or(0);
                let dtype = data
                    .pointer("/delta/type")
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                match dtype {
                    "text_delta" => {
                        let text = data
                            .pointer("/delta/text")
                            .and_then(|t| t.as_str())
                            .unwrap_or("");
                        if text.is_empty() {
                            Vec::new()
                        } else {
                            vec![openai_chunk(
                                &self.cid(),
                                self.created,
                                &self.model,
                                json!({"content": text}),
                                None,
                            )]
                        }
                    }
                    "input_json_delta" => {
                        let Some(&tool_idx) = self.tool_idx_by_block.get(&idx) else {
                            return Vec::new();
                        };
                        let args = data
                            .pointer("/delta/partial_json")
                            .and_then(|t| t.as_str())
                            .unwrap_or("");
                        if args.is_empty() {
                            return Vec::new();
                        }
                        vec![openai_chunk(
                            &self.cid(),
                            self.created,
                            &self.model,
                            json!({"tool_calls": [{"index": tool_idx, "function": {"arguments": args}}]}),
                            None,
                        )]
                    }
                    "thinking_delta" => {
                        let thinking = data
                            .pointer("/delta/thinking")
                            .and_then(|t| t.as_str())
                            .unwrap_or("");
                        if thinking.is_empty() {
                            Vec::new()
                        } else {
                            vec![openai_chunk(
                                &self.cid(),
                                self.created,
                                &self.model,
                                json!({"reasoning_content": thinking}),
                                None,
                            )]
                        }
                    }
                    "signature_delta" => {
                        let sig = data
                            .pointer("/delta/signature")
                            .and_then(|t| t.as_str())
                            .unwrap_or("");
                        if sig.is_empty() {
                            Vec::new()
                        } else {
                            vec![openai_chunk(
                                &self.cid(),
                                self.created,
                                &self.model,
                                json!({"signature": sig}),
                                None,
                            )]
                        }
                    }
                    "citations_delta" => {
                        let citation = data.pointer("/delta/citation").cloned();
                        match citation {
                            Some(c) => {
                                let annotations =
                                    crate::translate::responses::normalize_annotations(
                                        &Value::Array(vec![c]),
                                    );
                                if annotations.is_empty() {
                                    Vec::new()
                                } else {
                                    vec![openai_chunk(
                                        &self.cid(),
                                        self.created,
                                        &self.model,
                                        json!({"annotations": annotations}),
                                        None,
                                    )]
                                }
                            }
                            None => Vec::new(),
                        }
                    }
                    _ => Vec::new(),
                }
            }
            "message_delta" => {
                if let Some(sr) = data.pointer("/delta/stop_reason").and_then(|x| x.as_str()) {
                    self.finish = Some(claude_stop_to_finish_reason(sr).to_string());
                }
                if let Some(seq) = data.pointer("/delta/stop_sequence") {
                    if !seq.is_null() {
                        self.stop_sequence = Some(seq.clone());
                    }
                }
                if let Some(it) = data
                    .pointer("/usage/input_tokens")
                    .and_then(|x| x.as_i64())
                {
                    self.input_tokens = it;
                }
                if let Some(ot) = data
                    .pointer("/usage/output_tokens")
                    .and_then(|x| x.as_i64())
                {
                    self.output_tokens = ot;
                }
                if let Some(cr) = data
                    .pointer("/usage/cache_read_input_tokens")
                    .and_then(|x| x.as_i64())
                {
                    self.cache_read_tokens = cr;
                }
                if let Some(cw) = data
                    .pointer("/usage/cache_creation_input_tokens")
                    .and_then(|x| x.as_i64())
                {
                    self.cache_write_tokens = cw;
                }
                Vec::new()
            }
            "message_stop" => {
                // Emit usage on the finish chunk: it was tracked in state
                // and never sent, so streamed Claude turns reported no
                // token usage to OpenAI clients (and prompt_tokens must
                // include cache tokens, as in the non-streaming lane).
                let usage = self.openai_usage();
                let mut chunk = openai_chunk(
                    &self.cid(),
                    self.created,
                    &self.model,
                    json!({}),
                    Some(self.finish.clone().unwrap_or_else(|| "stop".to_string())),
                );
                chunk["usage"] = usage;
                if let Some(seq) = &self.stop_sequence {
                    chunk["choices"][0]["stop_sequence"] = seq.clone();
                }
                vec![chunk]
            }
            "ping" | "content_block_stop" => Vec::new(),
            "error" => {
                let msg = data
                    .pointer("/error/message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("upstream error");
                vec![json!({
                    "id": self.cid(),
                    "object": "chat.completion.chunk",
                    "created": self.created,
                    "model": self.model,
                    "choices": [],
                    "error": {"message": msg, "type": "upstream_error", "code": "upstream_stream_error"},
                })]
            }
            _ => Vec::new(),
        }
    }

    fn openai_usage(&self) -> Value {
        let cache_read = self.cache_read_tokens.max(0);
        let cache_write = self.cache_write_tokens.max(0);
        let output = self.output_tokens.max(0);
        let prompt = self
            .input_tokens
            .max(0)
            .saturating_add(cache_read)
            .saturating_add(cache_write);
        let mut usage = json!({
            "prompt_tokens": prompt,
            "completion_tokens": output,
            "total_tokens": prompt.saturating_add(output),
        });
        if cache_read > 0 || cache_write > 0 {
            // cache_creation_tokens is the canonical carrier for the
            // cache-write leg: without it history settled streamed
            // Claude cache-write (the expensive kind) as zero.
            usage["prompt_tokens_details"] = json!({
                "cached_tokens": cache_read,
                "cache_creation_tokens": cache_write,
            });
        }
        usage
    }

    fn cid(&self) -> String {
        format!("chatcmpl-{}", self.chunk_id.trim_start_matches("msg_"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chunk(delta: Value, finish: Option<&str>) -> Value {
        json!({
            "id": "chatcmpl-1", "object": "chat.completion.chunk", "created": 1, "model": "gpt-4o",
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish.map(|f| json!(f))}]
        })
    }

    #[test]
    fn openai_stream_to_claude_events_text() {
        let mut t = OpenaiToClaudeStream::new();
        let evs = t.translate(&chunk(json!({"role": "assistant"}), None), false);
        assert_eq!(evs[0].0, "message_start");
        assert_eq!(evs[0].1["message"]["role"], "assistant");

        let evs = t.translate(&chunk(json!({"content": "Hi"}), None), false);
        assert_eq!(evs[0].0, "content_block_start");
        assert_eq!(evs[0].1["index"], 0);
        assert_eq!(evs[1].0, "content_block_delta");
        assert_eq!(evs[1].1["delta"]["text"], "Hi");

        let evs = t.translate(&chunk(json!({}), Some("stop")), false);
        assert!(evs.iter().any(|(e, _)| e == "message_stop"));
        let delta_ev = evs.iter().find(|(e, _)| e == "message_delta").unwrap();
        assert_eq!(delta_ev.1["delta"]["stop_reason"], "end_turn");
        assert!(t.is_finished());
    }

    #[test]
    fn openai_stream_to_claude_tool_calls() {
        let mut t = OpenaiToClaudeStream::new();
        let _ = t.translate(&chunk(json!({"role": "assistant"}), None), false);
        let evs = t.translate(
            &chunk(
                json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                                       "function": {"name": "f", "arguments": ""}}]}),
                None,
            ),
            false,
        );
        assert_eq!(evs[0].0, "content_block_start");
        assert_eq!(evs[0].1["content_block"]["type"], "tool_use");
        assert_eq!(evs[0].1["content_block"]["name"], "f");

        let evs = t.translate(
            &chunk(
                json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"a\":"}}]}),
                None,
            ),
            false,
        );
        assert_eq!(evs[0].1["delta"]["type"], "input_json_delta");
        assert_eq!(evs[0].1["delta"]["partial_json"], "{\"a\":");

        let evs = t.translate(&chunk(json!({}), Some("tool_calls")), false);
        assert!(evs
            .iter()
            .any(|(e, d)| e == "message_delta" && d["delta"]["stop_reason"] == "tool_use"));
        assert!(evs.iter().any(|(e, _)| e == "message_stop"));
    }

    #[test]
    fn streamed_tool_ids_are_anthropic_safe_and_never_collide() {
        let mut t = OpenaiToClaudeStream::new();
        let _ = t.translate(&chunk(json!({"role": "assistant"}), None), false);
        let evs = t.translate(
            &chunk(
                json!({"tool_calls": [
                    {"index": 0, "id": "call.abc:123", "type": "function",
                     "function": {"name": "a", "arguments": ""}},
                    {"index": 1, "type": "function",
                     "function": {"name": "b", "arguments": ""}}
                ]}),
                None,
            ),
            false,
        );
        let starts: Vec<&Value> = evs
            .iter()
            .filter(|ev| ev.0 == "content_block_start")
            .map(|ev| &ev.1)
            .collect();
        assert_eq!(starts.len(), 2);
        assert_eq!(starts[0]["content_block"]["id"], "call_abc_123");
        let minted = starts[1]["content_block"]["id"].as_str().unwrap();
        assert!(
            minted.starts_with("tool_")
                && minted
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "an id-less streamed call still needs a unique safe id, got {minted}"
        );
        assert_ne!(
            starts[0]["content_block"]["id"].as_str().unwrap(),
            minted,
            "two tool calls in one turn must not share an id"
        );
    }

    #[test]
    fn claude_stream_to_openai_chunks() {
        let mut t = ClaudeToOpenaiStream::new();
        let ms = SseEvent {
            event: Some("message_start".into()),
            data: json!({"type":"message_start","message":{"id":"msg_9","model":"claude-3","usage":{"input_tokens":5}}}).to_string(),
        };
        let c = t.translate(&ms);
        assert_eq!(c[0]["choices"][0]["delta"]["role"], "assistant");
        assert_eq!(c[0]["id"], "chatcmpl-9");

        let bs = SseEvent {
            event: Some("content_block_start".into()),
            data: json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}).to_string(),
        };
        assert!(t.translate(&bs).is_empty());

        let d = SseEvent {
            event: Some("content_block_delta".into()),
            data: json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}).to_string(),
        };
        let c = t.translate(&d);
        assert_eq!(c[0]["choices"][0]["delta"]["content"], "ok");

        let md = SseEvent {
            event: Some("message_delta".into()),
            data: json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":7}}).to_string(),
        };
        assert!(t.translate(&md).is_empty());
        assert_eq!(t.finish.as_deref(), Some("length"));
        assert_eq!(t.output_tokens, 7);

        let stop = SseEvent {
            event: Some("message_stop".into()),
            data: json!({"type":"message_stop"}).to_string(),
        };
        let c = t.translate(&stop);
        assert_eq!(c[0]["choices"][0]["finish_reason"], "length");
    }

    #[test]
    fn claude_tool_stream_to_openai() {
        let mut t = ClaudeToOpenaiStream::new();
        let ms = SseEvent {
            event: Some("message_start".into()),
            data: json!({"type":"message_start","message":{"id":"msg_a","model":"claude","usage":{"input_tokens":5}}}).to_string(),
        };
        let _ = t.translate(&ms);
        let bs = SseEvent {
            event: Some("content_block_start".into()),
            data: json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu1","name":"get"}}).to_string(),
        };
        let c0 = t.translate(&bs);
        let dj = SseEvent {
            event: Some("content_block_delta".into()),
            data: json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"x\":1}"}}).to_string(),
        };
        // the first chunk carries the id and the name (OpenAI streaming
        // contract); the arguments arrive on the following chunks
        assert_eq!(c0[0]["choices"][0]["delta"]["tool_calls"][0]["id"], "tu1");
        assert_eq!(
            c0[0]["choices"][0]["delta"]["tool_calls"][0]["function"]["name"],
            "get"
        );
        assert_eq!(
            c0[0]["choices"][0]["delta"]["tool_calls"][0]["type"],
            "function"
        );
        let c = t.translate(&dj);
        assert_eq!(c[0]["choices"][0]["delta"]["tool_calls"][0]["index"], 0);
        assert_eq!(
            c[0]["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
            "{\"x\":1}"
        );
        assert!(
            c[0]["choices"][0]["delta"]["tool_calls"][0]
                .get("id")
                .is_none(),
            "argument chunks carry only the index"
        );
        let md = SseEvent {
            event: Some("message_delta".into()),
            data: json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":2}}).to_string(),
        };
        assert!(t.translate(&md).is_empty());
        let stop = SseEvent {
            event: Some("message_stop".into()),
            data: json!({"type":"message_stop"}).to_string(),
        };
        let c = t.translate(&stop);
        assert_eq!(c[0]["choices"][0]["finish_reason"], "tool_calls");
    }

    #[test]
    fn reasoning_stream_roundtrips_as_thinking_blocks() {
        let mut to_claude = OpenaiToClaudeStream::new();
        let events = to_claude.translate(&chunk(json!({"reasoning_content": "plan"}), None), false);
        assert!(events.iter().any(|(name, value)| {
            name == "content_block_start" && value["content_block"]["type"] == "thinking"
        }));
        assert!(events.iter().any(|(name, value)| {
            name == "content_block_delta" && value["delta"]["thinking"] == "plan"
        }));

        let mut to_openai = ClaudeToOpenaiStream::new();
        let start = SseEvent {
            event: Some("content_block_start".into()),
            data: json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}).to_string(),
        };
        let delta = SseEvent {
            event: Some("content_block_delta".into()),
            data: json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"plan"}}).to_string(),
        };
        let _ = to_openai.translate(&start);
        let chunks = to_openai.translate(&delta);
        assert_eq!(
            chunks[0]["choices"][0]["delta"]["reasoning_content"],
            "plan"
        );
    }
}

#[cfg(test)]
mod api_compat_edge_tests {
    use super::*;
    use serde_json::json;

    fn ev(data: Value) -> SseEvent {
        SseEvent {
            event: None,
            data: data.to_string(),
        }
    }

    #[test]
    fn claude_stream_chunks_share_one_id_and_carry_usage() {
        let mut t = ClaudeToOpenaiStream::new();
        let start = t.translate(&ev(json!({
            "type": "message_start",
            "message": {"id": "msg_9", "model": "claude-3",
                        "usage": {"input_tokens": 5, "cache_read_input_tokens": 95}}
        })));
        let delta = t.translate(&ev(json!({
            "type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "ok"}
        })));
        let _ = t.translate(&ev(json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 7}
        })));
        let stop = t.translate(&ev(json!({"type": "message_stop"})));
        assert_eq!(start[0]["id"], "chatcmpl-9");
        assert_eq!(delta[0]["id"], "chatcmpl-9", "mid-stream id must not flip back to msg_");
        assert_eq!(stop[0]["id"], "chatcmpl-9");
        assert_eq!(stop[0]["usage"]["prompt_tokens"], 100);
        assert_eq!(stop[0]["usage"]["completion_tokens"], 7);
        assert_eq!(stop[0]["usage"]["total_tokens"], 107);
        assert_eq!(
            stop[0]["usage"]["prompt_tokens_details"]["cached_tokens"], 95
        );
    }

    #[test]
    fn stream_usage_counts_saturate_and_clamp_negative_legs() {
        let mut t = ClaudeToOpenaiStream::new();
        let start = t.translate(&ev(json!({
            "type": "message_start",
            "message": {"id": "msg_1", "model": "claude",
                        "usage": {"input_tokens": i64::MAX,
                                  "cache_read_input_tokens": 1,
                                  "cache_creation_input_tokens": 1,
                                  "output_tokens": i64::MAX}}
        })));
        assert_eq!(start[0]["usage"]["prompt_tokens"], i64::MAX);
        assert_eq!(start[0]["usage"]["completion_tokens"], i64::MAX);
        assert_eq!(start[0]["usage"]["total_tokens"], i64::MAX);

        let mut t = ClaudeToOpenaiStream::new();
        let start = t.translate(&ev(json!({
            "type": "message_start",
            "message": {"id": "msg_1", "model": "claude",
                        "usage": {"input_tokens": -10,
                                  "cache_read_input_tokens": -90,
                                  "cache_creation_input_tokens": 5,
                                  "output_tokens": -3}}
        })));
        assert_eq!(start[0]["usage"]["prompt_tokens"], 5);
        assert_eq!(start[0]["usage"]["completion_tokens"], 0);
        assert_eq!(start[0]["usage"]["total_tokens"], 5);
        assert_eq!(
            start[0]["usage"]["prompt_tokens_details"]["cached_tokens"],
            0
        );
        assert_eq!(
            start[0]["usage"]["prompt_tokens_details"]["cache_creation_tokens"],
            5
        );
    }

    #[test]
    fn r27c_claude_stream_usage_roundtrips_cache_legs() {
        // Upstream Anthropic stream -> canonical chunks -> Anthropic
        // stream: input/cache_read/cache_creation must survive both
        // legs, in message_start and message_delta alike.
        let mut to_openai = ClaudeToOpenaiStream::new();
        let mut to_claude = OpenaiToClaudeStream::new();
        let mut events = Vec::new();
        for data in [
            json!({"type":"message_start","message":{"id":"msg_1","model":"claude-x",
                "usage":{"input_tokens":200,"cache_creation_input_tokens":30,
                         "cache_read_input_tokens":80,"output_tokens":1}}}),
            json!({"type":"content_block_start","index":0,
                "content_block":{"type":"thinking","thinking":"","signature":"sig-abc"}}),
            json!({"type":"content_block_delta","index":0,
                "delta":{"type":"thinking_delta","thinking":"plan"}}),
            json!({"type":"content_block_delta","index":0,
                "delta":{"type":"signature_delta","signature":"sig-abc"}}),
            json!({"type":"content_block_start","index":1,
                "content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":1,
                "delta":{"type":"text_delta","text":"hi"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},
                "usage":{"output_tokens":45}}),
            json!({"type":"message_stop"}),
        ] {
            for chunk in to_openai.translate(&ev(data)) {
                events.extend(to_claude.translate(&chunk, false));
            }
        }
        let start = events.iter().find(|(n, _)| n == "message_start").unwrap();
        assert_eq!(start.1["message"]["usage"]["input_tokens"], 200);
        assert_eq!(start.1["message"]["usage"]["cache_read_input_tokens"], 80);
        assert_eq!(start.1["message"]["usage"]["cache_creation_input_tokens"], 30);
        let delta = events.iter().find(|(n, _)| n == "message_delta").unwrap();
        assert_eq!(delta.1["usage"]["input_tokens"], 200);
        assert_eq!(delta.1["usage"]["output_tokens"], 45);
        assert_eq!(delta.1["usage"]["cache_read_input_tokens"], 80);
        assert_eq!(delta.1["usage"]["cache_creation_input_tokens"], 30);
        assert!(
            events.iter().any(|(n, v)| n == "content_block_delta"
                && v["delta"]["type"] == "signature_delta"
                && v["delta"]["signature"] == "sig-abc"),
            "thinking signature must survive: {events:?}"
        );
    }
}
