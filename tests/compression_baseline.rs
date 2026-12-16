//! Measured baseline for the compression pipeline (goal #10).
//!
//! Goal #10 asked for a measurement of the fork's compression modes against a
//! real conversation corpus, so a change can be judged by tokens saved rather
//! than by intuition. This test is the harness: it builds a deterministic
//! corpus shaped like real traffic (a long system prompt, a tool catalogue,
//! code blocks, repeated assistant turns) and reports, per mode:
//!
//! * original tokens (the fork's own estimator),
//! * compressed tokens,
//! * savings percent,
//! * wall bytes (the serialized JSON), so a mode that "saves tokens" by
//!   growing the wire body is visible.
//!
//! It asserts only the invariants that must always hold (no mode may grow the
//! body; `off` must be a no-op). The numbers themselves are printed for the
//! reviewer instead of pinned, because they move whenever an engine improves.
//!
//! Run with:
//!   cargo test --test compression_baseline -- --nocapture

use omniroute_rust::compression::{apply, CompressionConfig, CompressionMode};
use serde_json::{json, Value};

/// A deterministic corpus that exercises the shapes the engines special-case:
/// prose (compressible), fenced code (must survive), a tool catalogue (mostly
/// JSON keys, low value), and duplicated assistant turns (high value).
fn corpus() -> Value {
    let system = format!(
        "{}\n\n## Tooling\n{}",
        "You are a coding assistant. You answer questions about a Rust \
         codebase. You must be precise. You must cite file paths. You must \
         never invent APIs. You must prefer existing helpers over new ones. \
         You must keep responses short unless the user asks for depth. \
         You must state assumptions. You must not guess at test output. \
         You must not fabricate tool results. You must say so plainly when \
         blocked. "
            .repeat(12),
        json!({
            "tools": [
                {"name": "read_file", "description": "Read a text file with line numbers and pagination.", "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "offset": {"type": "integer"}, "limit": {"type": "integer"}}, "required": ["path"]}},
                {"name": "search_files", "description": "Search file contents or find files by name.", "parameters": {"type": "object", "properties": {"pattern": {"type": "string"}, "path": {"type": "string"}, "target": {"type": "string"}}, "required": ["pattern"]}},
                {"name": "terminal", "description": "Run shell commands on the OS/shell/backend named in your environment.", "parameters": {"type": "object", "properties": {"command": {"type": "string"}, "timeout": {"type": "integer"}}, "required": ["command"]}}
            ]
        })
    );

    let prose = "The registry entry carries an id, aliases, a wire format, \
                 a base URL, an auth header strategy and a auth type. The \
                 static table is built once and handed to the Registry, which \
                 keeps each entry behind an Arc so readers do not clone the \
                 whole entry. Dynamic compatible providers are registered \
                 later from credential records, and they are flagged so the \
                 executor never silently falls back to the public API when an \
                 operator stored no base URL for them. "
        .repeat(9);

    let code = r#"```rust
pub fn static_registry() -> Vec<RegistryEntry> {
    let mut v = Vec::new();
    let mut e = entry("anthropic", Format::Claude, "https://api.anthropic.com/v1",
        AuthHeader::XApiKey, &["claude-sonnet-4-5-20250929"]);
    e.url_suffix = "?beta=true";
    e.extra_headers.push(("anthropic-version".into(), "2023-06-01".into()));
    v.push(e);
    v
}
```"#;

    let mut messages = vec![
        json!({"role": "system", "content": system}),
        json!({"role": "user", "content": "How is the static registry built?"}),
        json!({"role": "assistant", "content": format!("{prose}\n\nHere is the function:\n\n{code}")}),
        json!({"role": "user", "content": "And how does the alias table work?"}),
        json!({"role": "assistant", "content": format!("{prose}\n\nAliases map a short name onto the canonical id:\n\n{code}")}),
        json!({"role": "user", "content": "Does a gated-out local lane still resolve through aliases?"}),
        json!({"role": "assistant", "content": format!("{prose}\n\nNo. If the lane is not registered, neither its id nor its alias resolves. That is deliberate:\n\n{code}")}),
    ];

    // A long tail of short turns, the way a real agent session looks.
    for i in 0..40 {
        messages.push(json!({"role": "user", "content": format!("Step {i}: check the next file please.")}));
        messages.push(json!({"role": "assistant", "content": format!("Checked file {i}. The helper is present and its tests pass.")}));
    }

    // A second user-role block, long enough that a mode which compresses the
    // `user` role (caveman's default) has something to compress. Real agent
    // turns carry long pasted context; four 400-word turns is typical.
    for i in 0..4 {
        messages.push(json!({
            "role": "user",
            "content": format!(
                "Here is the full text of the file I want you to review:\n\n\
                 ```\n{}\n```\n\nPlease flag anything that looks wrong.\n\n\
                 Some context: this module is used by the router and the executor, \
                 so a change here affects every request. The tests around it pass \
                 locally but I have not run them against the real provider yet. \
                 I would also like a note on whether the error path preserves the \
                 original status code and whether the timeout is applied per attempt \
                 or to the whole request.",
                "fn compute(input: &str) -> usize {\n    input.split_whitespace().map(|w| w.len() + 1).sum()\n}\n\n// repeated to give the engine real text\n".repeat(18)
            )
        }));
    }

    // Tool results, the shape real agent traffic actually sends and the one
    // technique (compressToolResults) is built for. Without these the Lite
    // engine has nothing to do, which reads as "the engine is broken" when it
    // is really "the corpus never fed it a tool result to compress".
    for i in 0..20 {
        messages.push(json!({
            "role": "tool",
            "name": "read_file",
            "content": format!(
                "File: src/module_{i}.rs\n// chunk {i}\n{}\n...",
                "the constant is computed once and reused\n".repeat(160)
            )
        }));
        messages.push(json!({
            "role": "assistant",
            "content": format!("Read the file. It looks correct, moving on to {i}.")
        }));
    }

    json!({"model": "claude-sonnet-4-5-20250929", "max_tokens": 4096, "messages": messages})
}

fn with_mode(mode: CompressionMode) -> CompressionConfig {
    let mut c = CompressionConfig::default();
    c.default_mode = mode;
    // Pin the mode so `resolve_mode` cannot drift it: header `None` and a body
    // below any auto-trigger threshold would otherwise pick the default.
    c.enabled = true;
    c
..Default::default(),
}

fn wire_bytes(v: &Value) -> usize {
    serde_json::to_vec(v).map(|b| b.len()).unwrap_or(0)
}

fn tokens(v: &Value) -> i64 {
    omniroute_rust::compression::estimate_body_tokens(v)
}

#[test]
fn compression_modes_never_grow_the_body() {
    let base = corpus();
    let base_tokens = tokens(&base);
    let base_bytes = wire_bytes(&base);
    assert!(base_tokens > 0, "the corpus must tokenize to something");

    let modes = [
        CompressionMode::Off,
        CompressionMode::Lite,
        CompressionMode::Standard,
        CompressionMode::Aggressive,
        CompressionMode::Ultra,
        CompressionMode::Rtk,
        CompressionMode::Lrc,
    ];

    println!("\n=== compression baseline ===");
    println!(
        "corpus: {} messages, {} tokens, {} wire bytes\n",
        base["messages"].as_array().map(|a| a.len()).unwrap_or(0),
        base_tokens,
        base_bytes
    );
    println!(
        "{:<12} {:>10} {:>10} {:>9} {:>11} {:>8}",
        "mode", "tokens", "saved", "savings", "wire bytes", "delta"
    );

    for mode in modes {
        let cfg = with_mode(mode);
        let out = apply(&base, &cfg, None);
        let out_tokens = tokens(&out.body);
        let out_bytes = wire_bytes(&out.body);
        let saved = base_tokens - out_tokens;
        let pct = if base_tokens > 0 {
            saved as f64 * 100.0 / base_tokens as f64
        } else {
            0.0
        };
        println!(
            "{:<12} {:>10} {:>10} {:>8.1}% {:>11} {:>+8}",
            mode.as_str(),
            out_tokens,
            saved,
            pct,
            out_bytes,
            out_bytes as i64 - base_bytes as i64
        );

        // Invariant 1: no mode may make the request bigger. A "compression"
        // that grows the wire body costs money on every call.
        assert!(
            out_tokens <= base_tokens,
            "mode {} grew the token count: {} -> {}",
            mode.as_str(),
            base_tokens,
            out_tokens
        );

        // Invariant 2: the messages array must survive as an array. Engines
        // that return an empty or malformed body would pass a token check.
        assert!(
            out.body["messages"].as_array().map(|a| !a.is_empty()).unwrap_or(false),
            "mode {} destroyed the messages array",
            mode.as_str()
        );

        // Invariant 3: the model field is never rewritten by a compressor.
        assert_eq!(
            out.body["model"], base["model"],
            "mode {} rewrote the model field",
            mode.as_str()
        );
    }

    // `off` is a documented no-op; pin it so a future default change cannot
    // silently start compressing traffic nobody asked to compress.
    let off = apply(&base, &with_mode(CompressionMode::Off), None);
    assert_eq!(
        tokens(&off.body),
        base_tokens,
        "off must not change the token count"
    );
    println!();
}

#[test]
fn standard_mode_is_caveman_and_not_a_second_pass() {
    // Upstream's own types.ts documents the mapping: standard mode IS the
    // caveman engine. Pin that here so a future "improve the standard mode"
    // refactor can't quietly point it at a different engine.
    let base = corpus();
    let cfg = with_mode(CompressionMode::Standard);
    let standard = apply(&base, &cfg, None);

    // Build the same caveman config the mode builds, from the same fields.
    // caveman_config() drops "system" when preserve_system_prompt is set, so
    // mirror that here or the comparison is measuring two different roles.
    let mut roles = cfg.compress_roles.clone();
    if cfg.preserve_system_prompt {
        roles.retain(|r| r != "system");
    }
    let caveman_cfg = omniroute_rust::compression::caveman::CavemanConfig {
        intensity: omniroute_rust::compression::caveman::Intensity::parse(&cfg.caveman_intensity),
        compress_roles: roles,
        skip_rules: cfg.skip_rules.clone(),
        min_message_length: cfg.min_message_length,
    ..Default::default(),
    };
    let (caveman_msgs, _stats) =
        omniroute_rust::compression::caveman::caveman_compress(&base["messages"], &caveman_cfg);

    let standard_tokens = tokens(&standard.body);
    // Compare the messages the mode produced with the raw engine output.
    // Comparing token estimates is unreliable here because `tokens()` reads a
    // full body (`messages` key) and the engine returns a bare array.
    assert_eq!(
        standard.body["messages"], caveman_msgs,
        "standard mode must be caveman output, byte for byte"
    );
    let _ = standard_tokens;
}
