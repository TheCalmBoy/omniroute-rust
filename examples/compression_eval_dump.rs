//! Dump compressed-context QA probes as JSON for weak-model fidelity eval.
//! Each probe: a conversation compressed by one engine, rendered as a
//! transcript, plus a question whose answer is checkable by substring.
//! Usage: cargo run --release -j2 --example compression_eval_dump > probes.json
use omniroute_rust::compression::{apply, estimate_body_tokens, CompressionConfig};
use serde_json::{json, Value};

fn transcript(body: &Value) -> String {
    let mut out = String::new();
    if let Some(msgs) = body.get("messages").and_then(|m| m.as_array()) {
        for m in msgs {
            let role = m.get("role").and_then(|r| r.as_str()).unwrap_or("?");
            if let Some(c) = m.get("content").and_then(|c| c.as_str()) {
                out.push_str(&format!("[{role}] {c}\n"));
            }
            if let Some(calls) = m.get("tool_calls").and_then(|c| c.as_array()) {
                for call in calls {
                    let name = call.pointer("/function/name").and_then(|n| n.as_str()).unwrap_or("?");
                    let args = call.pointer("/function/arguments").and_then(|a| a.as_str()).unwrap_or("");
                    out.push_str(&format!("[{role} tool_call {name}] {args}\n"));
                }
            }
        }
    }
    out
}

fn filler(seed: usize, n: usize) -> String {
    let parts = [
        "I would really appreciate a careful look at this because it is important to understand exactly what is going on before we change anything at all in the system.",
        "Thanks so much for your help, and please feel free to ask questions if anything is not completely clear, since I would rather clarify than guess at the details.",
        "In order to make progress we basically need to figure out whether the current approach is actually right, or whether there is a simpler way to do the same thing.",
        "It is worth noting the previous attempt did not work out as hoped, which is why I am coming back to this with a somewhat different idea in mind now.",
    ];
    (0..n).map(|i| parts[(seed + i) % parts.len()]).collect::<Vec<_>>().join(" ")
}

fn probe_corrections() -> (Value, &'static str, Vec<&'static str>) {
    let mut msgs = vec![json!({"role":"system","content":"Track corrections exactly; later instructions override earlier ones."})];
    let turns = [
        ("user", "Plan the launch for 2027-01-15 with a budget of 50000 euros and 12 engineers. The venue is Berlin."),
        ("assistant", "Draft: launch 2027-01-15, Berlin, 12 engineers, 50000 euros."),
        ("user", "Correction: the launch is NOT on 2027-01-15, it moved to 2027-02-03. Do not book anything before 2027-01-20."),
        ("assistant", "Updated: 2027-02-03, no bookings before 2027-01-20."),
        ("user", "Budget is 42500 euros, not 50000, and 9 engineers, not 12. Venue changed to Munich."),
        ("assistant", "Noted: 42500 euros, 9 engineers, Munich."),
        ("user", "Order: first freeze the API, then migrate the database, only then enable billing. Never enable billing before migration."),
        ("assistant", "Sequence: API freeze, migration, billing last."),
        ("user", "Limit: at most 3 retries, at least 2 confirmations, exactly 1 approver."),
        ("assistant", "Recorded."),
    ];
    for (i, (role, text)) in turns.iter().enumerate() {
        msgs.push(json!({"role": role, "content": format!("{text} {}", filler(i, 6))}));
    }
    msgs.push(json!({"role":"user","content":"placeholder"}));
    (json!({"model":"m","messages":msgs}),
     "What are the final launch date, budget, engineer count, city, and the required order of API freeze, database migration and billing? Answer tersely.",
     vec!["2027-02-03", "42500", "9", "Munich", "freeze"])
}

fn probe_agent() -> (Value, &'static str, Vec<&'static str>) {
    let mut msgs = vec![
        json!({"role":"system","content":"You are a coding agent."}),
        json!({"role":"user","content":"Fix the parser crash and the flaky export."}),
    ];
    let mut log = String::new();
    for i in 0..160 {
        log.push_str(&format!("2026-12-18T01:{:02}:00Z INFO worker-{} processed job {} in {}ms status=ok\n", i % 60, i % 4, 9000 + i, 10 + i % 30));
    }
    log.push_str("thread 'main' panicked at src/parser.rs:481:9: index out of bounds: the len is 17 but the index is 42\n");
    log.push_str("WARN export wrote 0 rows because the filter excluded every record\n");
    for step in 0..4 {
        msgs.push(json!({"role":"assistant","content":null,"tool_calls":[{"id":format!("c{step}"),"type":"function","function":{"name":"run_shell","arguments":"{\"command\":\"./run_export --verbose\"}"}}]}));
        msgs.push(json!({"role":"tool","tool_call_id":format!("c{step}"),"content": if step == 1 { log.clone() } else { format!("step {step} ok\n{}", filler(step, 4)) }}));
        msgs.push(json!({"role":"assistant","content":format!("Step {step} analysis. {}", filler(step + 2, 5))}));
    }
    let mut csv = String::from("id,customer,region,total_eur,status,note\n");
    for i in 0..90 {
        csv.push_str(&format!("{},customer_{},eu-west,{:.2},paid,standard delivery no special handling\n", 50000 + i, i % 31, 10.0 + i as f64));
    }
    csv.push_str("50137,customer_13,eu-west,777.77,paid,chargeback case CB-99001\n");
    msgs.push(json!({"role":"assistant","content":null,"tool_calls":[{"id":"c9","type":"function","function":{"name":"db_query","arguments":"{\"query\":\"export\"}"}}]}));
    msgs.push(json!({"role":"tool","tool_call_id":"c9","content":csv}));
    msgs.push(json!({"role":"assistant","content":format!("Export reviewed. {}", filler(3, 5))}));
    msgs.push(json!({"role":"user","content":"placeholder"}));
    (json!({"model":"m","messages":msgs}),
     "Where exactly did the parser panic (file, line, len and index), why did export write 0 rows, and which order id has a chargeback case? Answer tersely.",
     vec!["parser.rs:481", "17", "42", "0 rows", "50137"])
}

fn probe_json() -> (Value, &'static str, Vec<&'static str>) {
    let mut recs = vec![];
    for i in 0..60 {
        recs.push(json!({"order_id": format!("ORD-{:05}", 10000 + i), "customer": format!("customer_{}", i % 23),
            "region": "eu-west", "total_eur": 19.99 + i as f64 * 3.17, "status": "paid",
            "note": "standard delivery, no special handling requested by the customer at checkout"}));
    }
    recs[35]["order_id"] = json!("ORD-CANARY-33551");
    recs[35]["total_eur"] = json!(9876.54);
    recs[2]["note"] = json!("VIP account kestrel-whale-01, priority support");
    let pretty = serde_json::to_string_pretty(&Value::Array(recs)).unwrap();
    let mut msgs = vec![
        json!({"role":"system","content":"You are a data analyst."}),
        json!({"role":"user","content":format!("Analyze the order export. {}", filler(1, 4))}),
    ];
    for step in 0..4 {
        msgs.push(json!({"role":"assistant","content":null,"tool_calls":[{"id":format!("j{step}"),"type":"function","function":{"name":"db_query","arguments":"{\"query\":\"orders\"}"}}]}));
        msgs.push(json!({"role":"tool","tool_call_id":format!("j{step}"),"content": if step == 0 { pretty.clone() } else { format!("page {step} done") }}));
        msgs.push(json!({"role":"assistant","content":format!("Page {step} read. {}", filler(step, 4))}));
    }
    msgs.push(json!({"role":"user","content":"placeholder"}));
    (json!({"model":"m","messages":msgs}),
     "Which order id has total 9876.54, and which VIP account needs priority support? Answer tersely.",
     vec!["ORD-CANARY-33551", "kestrel-whale-01"])
}

fn probe_code() -> (Value, &'static str, Vec<&'static str>) {
    let mut code = String::from("Review this module:\n```rust\n");
    code.push_str("const MAX_RETRY_BUDGET_MS: u64 = 4725;\n");
    for i in 0..22 {
        code.push_str(&format!("pub fn handle_request_{i}(input: &str, attempt: u32) -> Result<String, String> {{\n    if input.is_empty() {{ return Err(format!(\"empty {i}\")); }}\n    Ok(format!(\"ok-{{}}-{{}}\", input.len(), attempt))\n}}\n\n"));
    }
    code.push_str("struct ZebraQuorumConfig { quorum: usize }\n```\n");
    let mut msgs = vec![
        json!({"role":"system","content":"You are a senior Rust engineer."}),
        json!({"role":"user","content":format!("{code} {}", filler(2, 5))}),
        json!({"role":"assistant","content":format!("Reviewing. The bug is in handle_request_13 where the cache key collides across attempts. {}", filler(4, 6))}),
    ];
    for step in 0..3 {
        msgs.push(json!({"role":"user","content":format!("Follow-up {step}: {}", filler(step + 1, 5))}));
        msgs.push(json!({"role":"assistant","content":format!("Answer {step}: {}", filler(step + 3, 5))}));
    }
    msgs.push(json!({"role":"user","content":"placeholder"}));
    (json!({"model":"m","messages":msgs}),
     "What is MAX_RETRY_BUDGET_MS, which function has the cache-key bug, and what is the quorum config struct named? Answer tersely.",
     vec!["4725", "handle_request_13", "ZebraQuorumConfig"])
}

fn main() {
    let probes = [
        ("corrections", probe_corrections()),
        ("agent", probe_agent()),
        ("json", probe_json()),
        ("code", probe_code()),
    ];
    let engines: Vec<(&str, Box<dyn Fn(&mut CompressionConfig) -> &'static str>)> = vec![
        ("off", Box::new(|_| "off")),
        ("lite", Box::new(|_| "lite")),
        ("aggressive", Box::new(|_| "aggressive")),
        ("ultra", Box::new(|_| "ultra")),
        ("caveman-full", Box::new(|c: &mut CompressionConfig| { c.caveman_intensity = "full".into(); c.compress_roles = vec!["user".into(), "assistant".into()]; "standard" })),
        ("caveman-lite", Box::new(|c: &mut CompressionConfig| { c.caveman_intensity = "lite".into(); "standard" })),
        ("rtk40", Box::new(|c: &mut CompressionConfig| { c.rtk_max_lines = 40; "rtk" })),
        ("lrc-balanced", Box::new(|c: &mut CompressionConfig| { c.lrc_profile = "balanced".into(); "lrc" })),
        ("lrc-aggressive", Box::new(|c: &mut CompressionConfig| { c.lrc_profile = "aggressive".into(); "lrc" })),
    ];
    let mut out = vec![];
    for (name, (body, question, expect)) in &probes {
        for (engine, setup) in &engines {
            let mut cfg = CompressionConfig { enabled: true, preserve_system_prompt: true, lrc_dump: false, ..Default::default() };
            let header = setup(&mut cfg);
            let applied = apply(body, &cfg, Some(header));
            out.push(json!({
                "probe": name,
                "engine": engine,
                "orig_tokens": estimate_body_tokens(body),
                "comp_tokens": estimate_body_tokens(&applied.body),
                "context": transcript(&applied.body),
                "question": question,
                "expect": expect,
            }));
        }
    }
    println!("{}", serde_json::to_string(&out).unwrap());
}
