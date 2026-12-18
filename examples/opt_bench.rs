//! Micro-benchmarks for the optimization sweep (catchup/OPTIMIZATION.md).
//!
//! Run: `cargo run --release --example opt_bench`
//! Each line is `name  ns/op` (best of 5 batches). Bodies are synthetic but
//! shaped like real agent traffic: many messages, a 20-tool catalogue with
//! nested schemas. Sizes printed first so numbers stay comparable.

use omniroute_rust::compression::{self, caveman, estimate, CompressionConfig, CompressionMode};
use omniroute_rust::registry::static_registry;
use omniroute_rust::router::quota::{LimitSet, QuotaLimits, QuotaTracker};
use omniroute_rust::router::selection::affinity_for_request;
use omniroute_rust::sse::SseParser;
use omniroute_rust::translate::schema_guard;
use serde_json::{json, Value};
use std::hint::black_box;
use std::time::Instant;

fn bench<T>(name: &str, iters: u32, mut f: impl FnMut() -> T) {
    // Warmup (also forces lazy statics).
    for _ in 0..(iters / 10).max(1) {
        black_box(f());
    }
    let mut best = f64::MAX;
    for _ in 0..5 {
        let start = Instant::now();
        for _ in 0..iters {
            black_box(f());
        }
        let ns = start.elapsed().as_nanos() as f64 / f64::from(iters);
        best = best.min(ns);
    }
    println!("{name:<44} {best:>12.0} ns/op");
}

fn tool(i: usize) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": format!("tool_{i}"),
            "description": "Reads a file from disk and returns its contents for inspection by the model, with optional line ranges.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Absolute path to the file"},
                    "offset": {"type": "integer", "minimum": 0},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 10000},
                    "options": {
                        "type": "object",
                        "properties": {
                            "encoding": {"type": "string", "enum": ["utf-8", "ascii", "latin1"]},
                            "follow": {"type": "boolean"}
                        },
                        "additionalProperties": false
                    },
                    "tags": {"type": "array", "items": {"type": "string"}, "minItems": 0}
                },
                "required": ["path"],
                "additionalProperties": false
            }
        }
    })
}

fn body(messages: usize, msg_chars: usize, tools: usize) -> Value {
    let filler = "The quick brown fox jumps over the lazy dog near the river bank. "
        .repeat(msg_chars / 66 + 1);
    let mut msgs = vec![json!({"role": "system", "content": filler[..msg_chars].to_string()})];
    for i in 0..messages {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        msgs.push(json!({"role": role, "content": filler[..msg_chars].to_string()}));
    }
    json!({
        "model": "some-provider/some-model",
        "messages": msgs,
        "tools": (0..tools).map(tool).collect::<Vec<_>>(),
        "temperature": 0.7,
        "max_tokens": 4096
    })
}

fn main() {
    let small = body(20, 2_000, 20); // ~82 KB class
    let large = body(100, 2_600, 20); // ~465 KB class
    for (label, b) in [("small", &small), ("large", &large)] {
        println!("{label} body: {} bytes serialized", serde_json::to_string(b).unwrap().len());
    }

    bench("estimate_body_tokens small", 2_000, || {
        compression::estimate_body_tokens(black_box(&small))
    });
    bench("estimate_body_tokens large", 500, || {
        compression::estimate_body_tokens(black_box(&large))
    });
    bench("estimate_value_tokens_official small", 2_000, || {
        estimate::estimate_value_tokens_official(black_box(&small))
    });

    // Compression OFF (the default): apply() should be near-free.
    let off_cfg = CompressionConfig::default();
    bench("compression::apply off small", 2_000, || {
        compression::apply(black_box(&small), &off_cfg, None).body
    });
    // Owned variant when present is benched via apply on a clone-free path in
    // chat_core; here clone+apply_owned approximates the old cost minus clone.
    bench("clone body small (reference)", 2_000, || black_box(&small).clone());
    // Owned apply on an already-owned body: clone cost is the caller's
    // input here, so compare against the clone reference above — the
    // delta is what apply itself adds (should be ~0 when off).
    bench("compression::apply_owned off small", 2_000, || {
        compression::apply_owned(black_box(&small).clone(), &off_cfg, None).body
    });

    // Caveman-lite (standard mode) over the small body.
    let std_cfg = CompressionConfig {
        enabled: true,
        default_mode: CompressionMode::Standard,
        ..CompressionConfig::default()
    };
    bench("compression::apply standard small", 200, || {
        compression::apply(black_box(&small), &std_cfg, None).body
    });
    let msgs = small["messages"].clone();
    bench("caveman_compress small messages", 200, || {
        caveman::caveman_compress(black_box(&msgs), &caveman::CavemanConfig::default()).0
    });

    // Schema normalize, 20 tools, each wire flavour.
    bench("schema normalize openai-wire 20 tools", 2_000, || {
        let mut b = json!({"tools": small["tools"].clone(), "messages": []});
        schema_guard::normalize_request_for_wire_in_place(&mut b, false, true, "openai", "gpt-x");
        b
    });
    bench("schema normalize responses-wire 20 tools", 2_000, || {
        let mut b = json!({"tools": small["tools"].clone(), "messages": []});
        schema_guard::normalize_request_for_wire_in_place(&mut b, true, false, "openai", "gpt-x");
        b
    });
    bench("schema normalize claude-wire 20 tools", 2_000, || {
        let mut b = json!({"tools": small["tools"].clone()});
        schema_guard::normalize_claude_request_tool_schemas_in_place(&mut b);
        b
    });
    // Repeat normalize on an already-normalized body (no clone in the
    // loop): the clean-catalogue walk cost alone.
    {
        let mut clean = json!({"tools": small["tools"].clone(), "messages": []});
        schema_guard::normalize_request_for_wire_in_place(&mut clean, false, true, "openai", "gpt-x");
        bench("schema normalize openai repeat (no clone)", 2_000, || {
            schema_guard::normalize_request_for_wire_in_place(
                black_box(&mut clean), false, true, "openai", "gpt-x")
        });
        let mut clean = json!({"tools": small["tools"].clone(), "messages": []});
        schema_guard::normalize_request_for_wire_in_place(&mut clean, true, false, "openai", "gpt-x");
        bench("schema normalize responses repeat (no clone)", 2_000, || {
            schema_guard::normalize_request_for_wire_in_place(
                black_box(&mut clean), true, false, "openai", "gpt-x")
        });
    }
    bench("coerce_tool_schemas alone", 2_000, || {
        schema_guard::coerce_tool_schemas(black_box(&small["tools"]))
    });
    bench("sanitize_tool_descriptions alone", 2_000, || {
        schema_guard::sanitize_tool_descriptions(black_box(&small["tools"]))
    });
    bench("inject string omission alone", 2_000, || {
        schema_guard::inject_optional_string_omission_for_tools(black_box(&small["tools"]))
    });
    bench("inject enum omission alone", 2_000, || {
        schema_guard::inject_optional_enum_omission_for_tools(black_box(&small["tools"]))
    });
    bench("reasoning inject alone", 2_000, || {
        schema_guard::inject_empty_reasoning_content_for_tool_calls(
            black_box(&small["messages"]), "openai", "gpt-x")
    });
    // Tools-only clone reference (what the old wire pass paid twice).
    bench("clone tools array (reference)", 2_000, || black_box(&small["tools"]).clone());

    // Quota check with all 12 limits configured.
    let set = LimitSet {
        rps: Some(1_000_000),
        tps: Some(1_000_000_000),
        rpm: Some(1_000_000),
        tpm: Some(1_000_000_000),
        rph: Some(1_000_000),
        tph: Some(1_000_000_000),
        rpd: Some(1_000_000),
        tpd: Some(1_000_000_000),
        rpw: Some(1_000_000),
        tpw: Some(1_000_000_000),
        rp_month: Some(1_000_000),
        tp_month: Some(1_000_000_000),
        ..LimitSet::default()
    };
    let mut limits = QuotaLimits::default();
    limits.provider_defaults.insert("openai".to_string(), set);
    let tracker = QuotaTracker::new(limits);
    let now = 1_767_225_600_000u64; // fixed instant; buckets stay put
    // Seed usage so rings are non-empty.
    for _ in 0..10 {
        let permit = tracker.acquire("openai", "acct", now);
        permit.release_at(now, 500, 500);
    }
    bench("quota check all-12 limits", 20_000, || {
        tracker.check("openai", "acct", black_box(now))
    });
    bench("quota try_acquire+release all-12", 20_000, || {
        let permit = tracker
            .try_acquire_with_reservation("openai", "acct", black_box(now), 1_000)
            .unwrap();
        permit.release_at(now, 500, 500);
    });

    bench("affinity_for_request small", 2_000, || {
        affinity_for_request(None, black_box(&small), 20_000)
    });
    bench("affinity_for_request session small", 2_000, || {
        affinity_for_request(Some("ses_abc"), black_box(&small), 20_000)
    });

    bench("static_registry rebuild", 2_000, || static_registry());

    // SSE parse: 100 small delta events in one chunk.
    let mut chunk = String::new();
    for i in 0..100 {
        chunk.push_str(&format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"token {i} \"}}}}]}}\n\n"
        ));
    }
    let chunk = chunk.into_bytes();
    bench("sse feed 100 events", 5_000, || {
        let mut parser = SseParser::default();
        parser.feed(black_box(&chunk)).unwrap()
    });
}
