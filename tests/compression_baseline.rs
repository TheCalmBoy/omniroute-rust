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

    json!({"model": "claude-sonnet-4-5-20250929", "max_tokens": 4096, "messages": messages})
}

fn with_mode(mode: CompressionMode) -> CompressionConfig {
    let mut c = CompressionConfig::default();
    c.default_mode = mode;
    // Pin the mode so `resolve_mode` cannot drift it: header `None` and a body
    // below any auto-trigger threshold would otherwise pick the default.
    c.enabled = true;
    c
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
fn aggressive_family_saves_more_than_lite() {
    // The modes are ordered by intent: lite < standard < aggressive < ultra.
    // A regression that makes a heavier mode save less than a lighter one is
    // almost always an engine being accidentally disabled.
    let base = corpus();
    let measured: Vec<(CompressionMode, i64)> = [
        CompressionMode::Lite,
        CompressionMode::Aggressive,
        CompressionMode::Ultra,
    ]
    .into_iter()
    .map(|m| (m, tokens(&apply(&base, &with_mode(m), None).body)))
    .collect();

    println!("\n=== mode ordering (lower is better) ===");
    for (m, t) in &measured {
        println!("{:<12} {}", m.as_str(), t);
    }
    println!();

    assert!(
        measured[1].1 <= measured[0].1,
        "aggressive ({}) should not save less than lite ({})",
        measured[1].1,
        measured[0].1
    );
    assert!(
        measured[2].1 <= measured[1].1,
        "ultra ({}) should not save less than aggressive ({})",
        measured[2].1,
        measured[1].1
    );
}
