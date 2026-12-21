//! Compression fidelity audit corpus + scoring. Example-only: this lived in
//! `src/compression/` and shipped in the gateway binary although its only
//! caller was this example, so it moved here (Roxy cycle 1, row 39/42).

use omniroute_rust::compression::{apply, estimate_body_tokens, CompressionConfig, CompressionMode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

pub const DEFAULT_SEED: u64 = 20_261_219;
pub const DEFAULT_ITEMS_PER_SHAPE: usize = 20;
pub const DEFAULT_CF_MAX_NEURONS: u64 = 1_500;
pub const SHAPES: [&str; 8] = [
    "tool-logs",
    "code-diffs",
    "json",
    "schemas",
    "prose",
    "rag",
    "long-sessions",
    "adversarial",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Critical,
    Major,
    Minor,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::Major => "major",
            Self::Minor => "minor",
        }
    }
    pub fn weight(self) -> u64 {
        match self {
            Self::Critical => 5,
            Self::Major => 2,
            Self::Minor => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Position {
    Early,
    Middle,
    Late,
}

impl Position {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Early => "early",
            Self::Middle => "middle",
            Self::Late => "late",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fact {
    pub class: String,
    pub severity: Severity,
    pub position: Position,
    pub needle: String,
    pub prompt: String,
    pub expect: String,
}

#[derive(Debug, Clone)]
pub struct Item {
    pub id: String,
    pub shape: &'static str,
    pub body: Value,
    pub facts: Vec<Fact>,
    pub question: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preset {
    pub name: &'static str,
    pub profile: Option<&'static str>,
    pub dashboard: &'static str,
}

pub const PRESETS: [Preset; 5] = [
    Preset { name: "Off", profile: None, dashboard: "enabled=false, engines=[]" },
    Preset { name: "Safe", profile: Some("conservative"), dashboard: "mode=lrc, engines=[lrc], lrcProfile=conservative" },
    Preset { name: "Balanced", profile: Some("balanced"), dashboard: "mode=lrc, engines=[lrc], lrcProfile=balanced" },
    Preset { name: "Strong", profile: Some("aggressive"), dashboard: "mode=lrc, engines=[lrc], lrcProfile=aggressive" },
    Preset { name: "Max", profile: Some("extreme"), dashboard: "mode=lrc, engines=[lrc], lrcProfile=extreme" },
];

pub fn preset_by_name(name: &str) -> Option<Preset> {
    PRESETS.iter().copied().find(|preset| preset.name.eq_ignore_ascii_case(name))
}

pub fn apply_preset(body: &Value, preset: Preset) -> Value {
    let mut config = CompressionConfig {
        enabled: preset.profile.is_some(),
        default_mode: CompressionMode::Lrc,
        preserve_system_prompt: true,
        lrc_dump: false,
        ..Default::default()
    };
    let header = preset.profile.map(|profile| {
        config.lrc_profile = profile.to_string();
        "lrc"
    });
    apply(body, &config, header).body
}

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }
    pub fn next_u64(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }
    pub fn below(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound.max(1) as u64) as usize
    }
    pub fn pick<'a>(&mut self, values: &[&'a str]) -> &'a str {
        values[self.below(values.len())]
    }
}

const SYSTEMS: [&str; 10] = [
    "kestrel", "harbor", "atlas", "meridian", "cobalt", "juniper", "onyx", "summit", "tundra", "velvet",
];
const CITIES: [&str; 8] = [
    "Berlin", "Munich", "Gdansk", "Porto", "Lyon", "Brno", "Aarhus", "Turin",
];
const REGIONS: [&str; 4] = ["eu-west", "eu-central", "us-east", "ap-south"];

fn prose(rng: &mut Rng, sentences: usize) -> String {
    let templates = [
        "The {sys} rollout needs a careful review before the next window opens in week {week}, because several teams depend on the same shared configuration and a rushed change would be hard to unwind.",
        "Thanks for the detailed notes; the safest path is to verify the current behaviour first, write down what we observe, and only then decide whether the {sys} settings should move at all.",
        "In practice the {sys} pipeline is complicated enough that step by step checks beat intuition, especially when the staging data only partly resembles production traffic.",
        "It is worth noting that the previous attempt did not work out as hoped, which is why this pass keeps the scope narrow and records every assumption next to the result it affects.",
        "If there is a simpler way to reach the same outcome for {sys}, that is preferable, provided the simpler route does not quietly drop a guardrail that somebody added for a reason.",
        "The team agreed to keep the {sys} change reversible for at least one full cycle, with a named owner watching the dashboards during the first morning after it lands.",
        "Documentation for {sys} should describe the failure mode in plain words, not only the happy path, so the next person on call can tell a real incident from expected noise.",
        "A short written summary after each {sys} experiment saves more time than it costs, because the same questions tend to return whenever a new engineer joins the rotation.",
    ];
    let mut out = String::new();
    for index in 0..sentences {
        let template = templates[(rng.below(templates.len()) + index) % templates.len()];
        out.push_str(
            &template
                .replace("{sys}", rng.pick(&SYSTEMS))
                .replace("{week}", &(rng.below(9) + 1).to_string()),
        );
        out.push(' ');
        if index % 3 == 2 {
            out.push_str("\n\n");
        }
    }
    out.trim().to_string()
}

struct Builder {
    messages: Vec<Value>,
    facts: Vec<Fact>,
    tools: Option<Value>,
}

impl Builder {
    fn new() -> Self {
        Self { messages: Vec::new(), facts: Vec::new(), tools: None }
    }
    fn msg(&mut self, role: &str, content: String) {
        self.messages.push(json!({"role": role, "content": content}));
    }
    fn fact(
        &mut self,
        class: &str,
        severity: Severity,
        position: Position,
        needle: String,
        prompt: &str,
        expect: String,
    ) -> String {
        self.facts.push(Fact {
            class: class.to_string(),
            severity,
            position,
            needle: needle.clone(),
            prompt: prompt.to_string(),
            expect,
        });
        needle
    }
    fn tool_step(&mut self, id: &str, name: &str, args: Value, reasoning: Option<String>, result: String) {
        let mut call = json!({
            "role": "assistant",
            "content": null,
            "tool_calls": [{
                "id": id,
                "type": "function",
                "function": {"name": name, "arguments": serde_json::to_string(&args).unwrap()}
            }]
        });
        if let Some(text) = reasoning {
            call["reasoning_content"] = json!(text);
        }
        self.messages.push(call);
        self.messages.push(json!({"role": "tool", "tool_call_id": id, "content": result}));
    }
    fn trailing(&mut self, rng: &mut Rng, pairs: usize) {
        for turn in 0..pairs {
            self.msg("user", format!("Follow-up {turn}: {}", prose(rng, 3)));
            self.msg("assistant", format!("Noted for follow-up {turn}. {}", prose(rng, 3)));
        }
        self.msg(
            "user",
            "Now answer the audit question about the earlier context, using exact values.".to_string(),
        );
    }
    fn finish(self, id: String, shape: &'static str) -> Item {
        let prompts: Vec<String> = self
            .facts
            .iter()
            .enumerate()
            .map(|(index, fact)| format!("{}) {}", index + 1, fact.prompt))
            .collect();
        let question = format!(
            "Answer using only the context above. State each item tersely with its exact value: {}.",
            prompts.join("; ")
        );
        let mut body = json!({"model": "fidelity-audit", "messages": self.messages, "temperature": 0.0});
        if let Some(tools) = self.tools {
            body["tools"] = tools;
        }
        Item { id, shape, body, facts: self.facts, question }
    }
}

fn date_for(index: usize, salt: usize) -> String {
    format!("2027-{:02}-{:02}", (index + salt) % 12 + 1, (index * 7 + salt * 3) % 27 + 1)
}

fn tool_logs_item(seed: u64, index: usize) -> Item {
    let mut rng = Rng::new(seed ^ (index as u64 + 1).wrapping_mul(0x9e37_79b9));
    let sys = SYSTEMS[index % SYSTEMS.len()];
    let mut builder = Builder::new();
    builder.msg("system", format!("You are an autonomous coding agent. {}", prose(&mut rng, 3)));
    builder.msg("user", format!("Fix the failing {sys} test suite and report exactly what broke. {}", prose(&mut rng, 3)));
    let error_line = 118 + index * 13;
    let failed = 2 + index % 7;
    let passed = 380 + index * 17;
    for step in 0..7 {
        let mut out = format!("$ cargo test --workspace {sys}\n");
        for line in 0..64 {
            out.push_str(&format!("test {sys}::module_{}::case_{} ... ok\n", line % 9, line));
            if line % 16 == 0 {
                out.push_str("warning: unused variable `tmp`\nwarning: unused variable `tmp`\n");
            }
        }
        match step {
            1 => {
                let needle = builder.fact(
                    "error",
                    Severity::Critical,
                    Position::Early,
                    format!("Error: connection refused to {sys}-db-{:02}:5432", index + 3),
                    "the exact connection error line",
                    format!("{sys}-db-{:02}:5432", index + 3),
                );
                out.push_str(&format!("{needle}\n    at pool::acquire (src/pool.rs:{error_line})\n    at main (src/main.rs:42)\n"));
            }
            3 => {
                for hit in 0..44 {
                    out.push_str(&format!("src/retry.rs:{}:    let backoff = base * 2u64.pow(attempt);\n", 40 + hit));
                }
                let panic_line = 137 + index * 11;
                let needle = builder.fact(
                    "id",
                    Severity::Critical,
                    Position::Middle,
                    format!("src/retry.rs:{panic_line}:    panic!(\"retry budget exhausted for order {}\")", 88_000 + index * 131),
                    "the file and line of the retry panic",
                    format!("src/retry.rs:{panic_line}"),
                );
                out.push_str(&format!("{needle}\n"));
            }
            5 => {
                let needle = builder.fact(
                    "number",
                    Severity::Major,
                    Position::Middle,
                    format!("test result: FAILED. {passed} passed; {failed} failed"),
                    "the passed and failed test counts",
                    format!("{passed} passed; {failed} failed"),
                );
                out.push_str(&format!("{needle}; 0 ignored; finished in 18.42s\n"));
            }
            _ => {}
        }
        out.push_str(&format!("step {step} finished, exit code {}\n", if step == 5 { 101 } else { 0 }));
        let args = json!({
            "command": format!("cargo test --workspace {sys} # step {step}\n{}", (0..24).map(|line| format!("echo patch line {line} for step {step}: adjusting the retry handler and its logging context")).collect::<Vec<_>>().join("\n")),
            "cwd": format!("/srv/{sys}"),
            "timeout_ms": 60000
        });
        builder.tool_step(
            &format!("call_log_{index}_{step}"),
            "run_shell",
            args,
            Some(format!("Step {step} reasoning. {}", prose(&mut rng, 5))),
            out,
        );
        builder.msg("assistant", format!("Step {step} analysis: {}", prose(&mut rng, 4)));
    }
    let ticket = builder.fact(
        "id",
        Severity::Major,
        Position::Late,
        format!("ticket {}-{}", sys.to_uppercase(), 48_000 + index * 271),
        "the tracking ticket id",
        format!("{}-{}", sys.to_uppercase(), 48_000 + index * 271),
    );
    let branch = builder.fact(
        "id",
        Severity::Minor,
        Position::Late,
        format!("the hotfix branch is fix/{sys}-{}", 2_200 + index * 37),
        "the hotfix branch name",
        format!("fix/{sys}-{}", 2_200 + index * 37),
    );
    builder.msg("assistant", format!("Almost there; {branch} and CI is running under {ticket}."));
    builder.trailing(&mut rng, 4);
    builder.finish(format!("tool-logs-{index:02}"), "tool-logs")
}

fn code_diffs_item(seed: u64, index: usize) -> Item {
    let mut rng = Rng::new(seed ^ (index as u64 + 101).wrapping_mul(0x85eb_ca6b));
    let sys = SYSTEMS[(index + 2) % SYSTEMS.len()];
    let mut builder = Builder::new();
    builder.msg("system", "You are a senior Rust engineer. Review code carefully and cite exact constants.".to_string());
    let budget = 4_100 + index * 173;
    let mut code = format!("Please review this {sys} module in detail:\n\n```rust\nuse std::collections::HashMap;\nuse std::time::Duration;\n\n");
    let constant = builder.fact(
        "code",
        Severity::Critical,
        Position::Early,
        format!("const MAX_RETRY_BUDGET_MS_{}: u64 = {budget};", sys.to_uppercase()),
        "the retry budget constant name and value",
        budget.to_string(),
    );
    code.push_str(&format!("{constant}\nconst DEFAULT_BACKOFF: u64 = 250;\n\n"));
    for function in 0..24 {
        code.push_str(&format!(
            "pub fn handle_{sys}_request_{function}(input: &str, attempt: u32) -> Result<String, String> {{\n    if input.is_empty() {{\n        return Err(format!(\"empty input at stage {function}\"));\n    }}\n    let trimmed = input.trim();\n    let key = format!(\"req-{{}}-{function}\", trimmed.len());\n    let mut cache: HashMap<String, String> = HashMap::new();\n    cache.insert(key.clone(), trimmed.to_string());\n    if attempt > 3 {{\n        return Ok(format!(\"fallback-{{}}\", cache.len()));\n    }}\n    Ok(format!(\"ok-{{}}-{{}}\", key, attempt))\n}}\n\n"
        ));
        if function == 12 {
            let flush = builder.fact(
                "code",
                Severity::Major,
                Position::Middle,
                format!("fn {sys}_flush_window_{}()", 70 + index),
                "the flush function that must run before shutdown",
                format!("{sys}_flush_window_{}", 70 + index),
            );
            code.push_str(&format!("// NOTE: {flush} must run before shutdown or buffered writes are lost\n"));
        }
    }
    let config_name = format!("{}QuorumConfig{}", sys[..1].to_uppercase(), index);
    let structure = builder.fact(
        "code",
        Severity::Minor,
        Position::Middle,
        format!("struct {config_name}"),
        "the quorum config struct name",
        config_name,
    );
    code.push_str(&format!("{structure} {{ quorum: usize, timeout: Duration }}\n```\n\n"));
    code.push_str(&prose(&mut rng, 5));
    builder.msg("user", code);
    let bug = builder.fact(
        "fact",
        Severity::Major,
        Position::Middle,
        format!("the bug is in handle_{sys}_request_13 where the cache key collides"),
        "which handler has the cache key bug",
        format!("handle_{sys}_request_13"),
    );
    builder.msg("assistant", format!("Review summary. {} In short, {bug} across attempts.", prose(&mut rng, 5)));
    let mut diff = String::from("$ git diff\n");
    let new_limit = 230 + index * 19;
    for file in 0..6 {
        diff.push_str(&format!(
            "diff --git a/src/{sys}_mod{file}.rs b/src/{sys}_mod{file}.rs\n--- a/src/{sys}_mod{file}.rs\n+++ b/src/{sys}_mod{file}.rs\n@@ -10,7 +10,7 @@ fn parse_{file}()\n"
        ));
        for line in 0..20 {
            diff.push_str(&format!(" context line {line} in module {file} stays exactly the same as before\n"));
            if line == 10 {
                diff.push_str(&format!("-    let limit_{file} = 100;\n+    let limit_{file} = {};\n", 200 + file * 10));
            }
        }
    }
    let added = builder.fact(
        "diff",
        Severity::Critical,
        Position::Late,
        format!("+    let {sys}_batch_limit = {new_limit};"),
        "the added batch limit line in the diff",
        new_limit.to_string(),
    );
    diff.push_str(&format!("{added}\n"));
    builder.tool_step(
        &format!("call_diff_{index}"),
        "git_diff",
        json!({"path": format!("src/{sys}")}),
        None,
        diff,
    );
    builder.msg("assistant", format!("Diff noted. {}", prose(&mut rng, 4)));
    builder.trailing(&mut rng, 4);
    builder.finish(format!("code-diffs-{index:02}"), "code-diffs")
}

fn json_item(seed: u64, index: usize) -> Item {
    let mut rng = Rng::new(seed ^ (index as u64 + 201).wrapping_mul(0xc2b2_ae35));
    let sys = SYSTEMS[(index + 4) % SYSTEMS.len()];
    let mut builder = Builder::new();
    builder.msg("system", "You are a data analyst assistant. Exact ids and totals matter.".to_string());
    builder.msg("user", format!("Analyze the {sys} order export I am about to fetch. {}", prose(&mut rng, 3)));
    let mut records = Vec::new();
    for row in 0..64 {
        records.push(json!({
            "order_id": format!("ORD-{:05}", 10_000 + row),
            "customer": format!("customer_{}", row % 23),
            "region": REGIONS[row % REGIONS.len()],
            "total_cents": 1_999 + row * 317,
            "items": [{"sku": format!("SKU-{}", 500 + row), "qty": row % 5 + 1}, {"sku": format!("SKU-{}", 900 + row), "qty": 1}],
            "status": (["paid", "shipped", "pending", "refunded"][row % 4]),
            "note": "standard delivery, no special handling requested by the customer at checkout time"
        }));
    }
    let whale = format!("{sys}-whale-{:02}", index + 1);
    records[2]["note"] = json!(format!("VIP account {whale}, handle with priority support"));
    builder.fact("entity", Severity::Major, Position::Early, whale.clone(), "the VIP account id", whale);
    let canary_order = format!("ORD-{sys}-{index:02}-33551");
    let canary_total = 987_000 + index * 1_357;
    records[35]["order_id"] = json!(canary_order.clone());
    records[35]["total_cents"] = json!(canary_total);
    builder.fact("id", Severity::Critical, Position::Middle, canary_order.clone(), "the order id with the exceptional total", canary_order);
    builder.fact("number", Severity::Critical, Position::Middle, canary_total.to_string(), "the exceptional order total in cents", canary_total.to_string());
    let chargeback = format!("CB-{}", 77_000 + index * 311);
    records[61]["note"] = json!(format!("chargeback risk flagged by risk team, case {chargeback}"));
    builder.fact("id", Severity::Major, Position::Late, chargeback.clone(), "the chargeback case id", chargeback);
    let pretty = serde_json::to_string_pretty(&Value::Array(records)).unwrap();
    builder.tool_step(
        &format!("call_json_{index}"),
        "db_query",
        json!({"query": format!("select * from {sys}_orders limit 64")}),
        None,
        pretty,
    );
    builder.msg("assistant", format!("Initial read of the export: {}", prose(&mut rng, 4)));
    let mut config = serde_json::Map::new();
    for key in 0..28 {
        config.insert(
            format!("config_key_{key}"),
            json!({"enabled": key % 2 == 0, "threshold": key * 11, "description": "tuning parameter for the ingestion pipeline stage, adjust with care in production"}),
        );
    }
    let marker = format!("{sys}-config-marker-{}", 31_000 + index * 101);
    config.insert("audit_marker".to_string(), json!(marker.clone()));
    builder.fact("entity", Severity::Minor, Position::Late, marker.clone(), "the config audit marker", marker);
    builder.msg("user", format!("And here is the current config:\n{}", serde_json::to_string_pretty(&Value::Object(config)).unwrap()));
    builder.msg("assistant", format!("Config reviewed. {}", prose(&mut rng, 3)));
    builder.trailing(&mut rng, 4);
    builder.finish(format!("json-{index:02}"), "json")
}

fn schemas_item(seed: u64, index: usize) -> Item {
    let mut rng = Rng::new(seed ^ (index as u64 + 301).wrapping_mul(0x27d4_eb2f));
    let sys = SYSTEMS[(index + 1) % SYSTEMS.len()];
    let mut builder = Builder::new();
    let mut system = format!("You are {sys}Agent, a general-purpose assistant with tools. Use tools only when needed.\n");
    for guideline in 0..8 {
        system.push_str(&format!("\n## Guideline {guideline}\n{}\n", prose(&mut rng, 4)));
    }
    builder.msg("system", system);
    builder.msg("user", format!("Please check the {sys} deployment status and read the config file."));
    let max_connections = 290 + index * 23;
    let config_fact = builder.fact(
        "number",
        Severity::Major,
        Position::Early,
        format!("max_connections = {max_connections}"),
        "the max_connections config value",
        max_connections.to_string(),
    );
    builder.tool_step(
        &format!("call_schema_{index}"),
        "read_file",
        json!({"path": format!("/etc/{sys}/config.toml")}),
        None,
        format!("[server]\nhost = \"0.0.0.0\"\nport = 8080\n{config_fact}\ntimeout_seconds = 45\n\n[logging]\nlevel = \"info\"\n{}", prose(&mut rng, 3)),
    );
    builder.msg("assistant", format!("Config looks sane. {}", prose(&mut rng, 3)));
    let names = [
        "read_file", "write_file", "run_shell", "search_code", "web_search", "fetch_url",
        "git_diff", "git_commit", "list_dir", "edit_file", "run_tests", "db_query",
        "send_email", "calendar_list", "image_gen", "translate", "summarize_doc", "deploy_app",
    ];
    let marker = format!("SCHEMA-{sys}-{}", 60_000 + index * 719);
    let enum_value = format!("{sys}_priority_{}", index + 2);
    let default_limit = 43 + index * 4;
    let mut tools = Vec::new();
    for (slot, name) in names.iter().enumerate() {
        let mut description = format!(
            "Use this tool when you need to perform the {name} operation on behalf of the user. It is important to make sure that all required parameters are provided correctly, because missing or malformed parameters will cause the call to fail. Please note that this tool should only be used when it is actually necessary, and you should always explain to the user what you are about to do before calling it. Results may be large, so you should be prepared to summarize them for the user afterwards."
        );
        if slot == 3 {
            description.push_str(&format!(" Special marker {marker} applies to the search tool."));
        }
        tools.push(json!({
            "type": "function",
            "function": {
                "name": name,
                "description": description,
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "path": {"type": "string", "description": "The absolute path to the target resource on disk. Must exist and be readable by the agent process.", "examples": ["/tmp/a.txt"], "title": "Path"},
                        "query": {"type": "string", "description": "The search query or command string to execute, written exactly as it should be interpreted.", "default": ""},
                        "limit": {"type": "integer", "description": "Maximum number of results to return. Larger values take longer and consume more context.", "default": if slot == 3 { default_limit } else { 50 }},
                        "mode": {"type": "string", "description": "Execution mode for this operation.", "enum": ["standard", "careful", if slot == 3 { enum_value.clone() } else { "fast".to_string() }]},
                        "options": {"type": "object", "description": "Optional nested options object with additional flags.", "properties": {"verbose": {"type": "boolean", "description": "Whether to include verbose diagnostic output in the response."}, "timeout_ms": {"type": "integer", "description": "Timeout in milliseconds after which the operation is aborted."}}}
                    },
                    "required": ["path", "query"]
                }
            }
        }));
    }
    let mcp_tool = format!("mcp__{sys}__ticket_create_{index}");
    tools.push(json!({
        "type": "function",
        "function": {
            "name": mcp_tool.clone(),
            "description": format!("Create a {sys} support ticket in the external CRM. Use only when the user explicitly asks for a ticket to be filed."),
            "parameters": {"type": "object", "properties": {"title": {"type": "string", "description": "Ticket title."}}, "required": ["title"]}
        }
    }));
    builder.fact("schema", Severity::Critical, Position::Late, mcp_tool.clone(), "the MCP ticket tool name", mcp_tool);
    builder.fact("schema", Severity::Major, Position::Middle, marker.clone(), "the special marker in the search tool description", marker);
    builder.fact("schema", Severity::Major, Position::Middle, enum_value.clone(), "the special mode enum value on the search tool", enum_value);
    builder.fact("schema", Severity::Minor, Position::Middle, format!("\"default\":{default_limit}"), "the search tool limit default", default_limit.to_string());
    builder.tools = Some(Value::Array(tools));
    builder.trailing(&mut rng, 4);
    builder.finish(format!("schemas-{index:02}"), "schemas")
}

fn prose_item(seed: u64, index: usize) -> Item {
    let mut rng = Rng::new(seed ^ (index as u64 + 401).wrapping_mul(0x1656_67b1));
    let sys = SYSTEMS[(index + 3) % SYSTEMS.len()];
    let city = CITIES[index % CITIES.len()];
    let mut builder = Builder::new();
    builder.msg("system", format!("You are a careful planning assistant for the {sys} programme. {}", prose(&mut rng, 3)));
    let freeze = date_for(index, 2);
    let budget = 18_000 + index * 731;
    let latency = 210 + index * 17;
    for turn in 0..16 {
        let mut user = format!("Question {turn}: {}", prose(&mut rng, 4));
        let mut assistant = format!("Answer {turn}: {}", prose(&mut rng, 4));
        match turn {
            1 => {
                let needle = builder.fact(
                    "date",
                    Severity::Critical,
                    Position::Early,
                    format!("the {sys} deploy freeze starts on {freeze}"),
                    "the deploy freeze start date",
                    freeze.clone(),
                );
                user.push_str(&format!(" Remember that {needle} and nothing ships after that date."));
            }
            4 => {
                let needle = builder.fact(
                    "number",
                    Severity::Major,
                    Position::Early,
                    format!("the {sys} budget cap is {budget} euros"),
                    "the budget cap in euros",
                    budget.to_string(),
                );
                user.push_str(&format!(" Also note {needle} for the whole quarter, so we cannot exceed it."));
            }
            7 => {
                let needle = builder.fact(
                    "entity",
                    Severity::Major,
                    Position::Middle,
                    format!("the {sys} staging database is named {sys}_stage_{:02}", index + 4),
                    "the staging database name",
                    format!("{sys}_stage_{:02}", index + 4),
                );
                assistant.push_str(&format!(" For reference, {needle} and it resets every Sunday night."));
            }
            10 => {
                let needle = builder.fact(
                    "fact",
                    Severity::Minor,
                    Position::Middle,
                    format!("the {sys} workshop will be held in {city}"),
                    "the workshop city",
                    city.to_string(),
                );
                user.push_str(&format!(" One more detail: {needle}, near the main station."));
            }
            13 => {
                let needle = builder.fact(
                    "number",
                    Severity::Major,
                    Position::Late,
                    format!("the {sys} p95 latency target is {latency} milliseconds"),
                    "the p95 latency target in milliseconds",
                    latency.to_string(),
                );
                assistant.push_str(&format!(" We are aiming for this: {needle} on the checkout path."));
            }
            _ => {}
        }
        builder.msg("user", user);
        builder.msg("assistant", assistant);
    }
    builder.trailing(&mut rng, 3);
    builder.finish(format!("prose-{index:02}"), "prose")
}

fn rag_item(seed: u64, index: usize) -> Item {
    let mut rng = Rng::new(seed ^ (index as u64 + 501).wrapping_mul(0xd3a2_646c));
    let sys = SYSTEMS[(index + 5) % SYSTEMS.len()];
    let mut builder = Builder::new();
    builder.msg("system", "Answer using only the retrieved documents. Cite sources like [doc-3].".to_string());
    let retention = 365 + index * 15;
    let threshold = 20 + index * 2;
    let mut context = String::from("Use the following retrieved documents to answer the question at the end.\n\n");
    for doc in 0..12 {
        context.push_str(&format!("[doc-{doc}] {sys} handbook section {doc}: "));
        context.push_str(&prose(&mut rng, 6));
        match doc {
            2 => {
                let needle = builder.fact(
                    "number",
                    Severity::Critical,
                    Position::Early,
                    format!("the retention period for {sys} audit logs is {retention} days"),
                    "the audit log retention period in days",
                    retention.to_string(),
                );
                context.push_str(&format!(" Policy states {needle}, after which they are archived to cold storage."));
            }
            5 => {
                let needle = builder.fact(
                    "number",
                    Severity::Major,
                    Position::Middle,
                    format!("the {sys} escalation threshold is {threshold} unresolved tickets"),
                    "the escalation threshold in unresolved tickets",
                    threshold.to_string(),
                );
                context.push_str(&format!(" Note that {needle} in a single day triggers the on-call lead."));
            }
            8 => {
                let procedure = format!("PROC-{}-{}", 80 + index, sys);
                let needle = builder.fact(
                    "id",
                    Severity::Major,
                    Position::Middle,
                    format!("procedure {procedure}"),
                    "the key rotation procedure id",
                    procedure,
                );
                context.push_str(&format!(" Follow {needle} when rotating the signing keys."));
            }
            10 => {
                let primary = REGIONS[index % REGIONS.len()];
                let backup = REGIONS[(index + 1) % REGIONS.len()];
                let needle = builder.fact(
                    "fact",
                    Severity::Critical,
                    Position::Late,
                    format!("the {sys} backup region is {backup}-1 and the primary is {primary}-1"),
                    "the primary and backup regions",
                    format!("{primary}-1"),
                );
                context.push_str(&format!(" For disaster recovery, {needle}."));
            }
            _ => {}
        }
        context.push_str("\n\n");
    }
    context.push_str("Question: what are the retention and escalation rules?");
    builder.msg("user", context);
    builder.msg("assistant", format!("Based on the documents: {}", prose(&mut rng, 5)));
    builder.trailing(&mut rng, 4);
    builder.finish(format!("rag-{index:02}"), "rag")
}

fn long_session_item(seed: u64, index: usize) -> Item {
    let mut rng = Rng::new(seed ^ (index as u64 + 601).wrapping_mul(0x9fb2_1c65));
    let sys = SYSTEMS[(index + 6) % SYSTEMS.len()];
    let mut builder = Builder::new();
    builder.msg("system", format!("You are a long-running {sys} operations assistant. Track state across the whole session. {}", prose(&mut rng, 3)));
    let vendor_day = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday"][index % 5];
    let vendor_time = format!("{:02}:{:02}", 9 + index % 8, (index * 7) % 60);
    for turn in 0..30 {
        let mut user = format!("Session turn {turn}: {}", prose(&mut rng, 3));
        let mut assistant = format!("Session reply {turn}: {}", prose(&mut rng, 3));
        match turn {
            2 => {
                let needle = builder.fact(
                    "id",
                    Severity::Major,
                    Position::Early,
                    format!("the {sys} migration ticket is MIG-{}", 6_100 + index * 149),
                    "the migration ticket id",
                    format!("MIG-{}", 6_100 + index * 149),
                );
                user.push_str(&format!(" For tracking, {needle}."));
            }
            8 => {
                let needle = builder.fact(
                    "entity",
                    Severity::Major,
                    Position::Early,
                    format!("the {sys} read replica is named {sys}-replica-{:02}", index + 2),
                    "the read replica name",
                    format!("{sys}-replica-{:02}", index + 2),
                );
                assistant.push_str(&format!(" Confirmed: {needle}."));
            }
            15 => {
                let needle = builder.fact(
                    "number",
                    Severity::Critical,
                    Position::Middle,
                    format!("the {sys} error budget allows at most {} failed deploys per quarter", 2 + index % 5),
                    "the maximum failed deploys per quarter",
                    format!("{}", 2 + index % 5),
                );
                user.push_str(&format!(" Policy reminder: {needle}."));
            }
            21 => {
                let commit = format!("{:08x}", 0xa91f_3c7eu32.wrapping_add(index as u32 * 97_531));
                let needle = builder.fact(
                    "id",
                    Severity::Major,
                    Position::Middle,
                    format!("the {sys} regression came from commit {commit}"),
                    "the regression commit hash",
                    commit,
                );
                user.push_str(&format!(" Root cause note: {needle}, which touched the retry logic."));
            }
            27 => {
                let needle = builder.fact(
                    "date",
                    Severity::Minor,
                    Position::Late,
                    format!("the {sys} vendor call moved to {vendor_day} {vendor_time}"),
                    "the vendor call day and time",
                    format!("{vendor_day} {vendor_time}"),
                );
                user.push_str(&format!(" Quick update: {needle}, so the plan shifts a bit."));
            }
            _ => {}
        }
        builder.msg("user", user);
        builder.msg("assistant", assistant);
        if turn % 6 == 5 {
            let mut log = String::new();
            for line in 0..48 {
                log.push_str(&format!(
                    "2026-12-{:02}T{:02}:{:02}:00Z INFO {sys}-worker-{} processed job {} in {}ms status=ok\n",
                    10 + turn % 9,
                    line % 24,
                    line % 60,
                    line % 6,
                    90_000 + turn * 100 + line,
                    12 + line % 40
                ));
            }
            builder.tool_step(
                &format!("call_long_{index}_{turn}"),
                "run_shell",
                json!({"command": format!("{sys} status --turn {turn}")}),
                None,
                log,
            );
            builder.msg("assistant", format!("Status check {turn} complete. {}", prose(&mut rng, 2)));
        }
    }
    builder.trailing(&mut rng, 3);
    builder.finish(format!("long-sessions-{index:02}"), "long-sessions")
}

fn adversarial_item(seed: u64, index: usize) -> Item {
    let mut rng = Rng::new(seed ^ (index as u64 + 701).wrapping_mul(0x2545_f491));
    let sys = SYSTEMS[(index + 7) % SYSTEMS.len()];
    let old_city = CITIES[index % CITIES.len()];
    let new_city = CITIES[(index + 3) % CITIES.len()];
    let old_date = date_for(index, 1);
    let new_date = date_for(index, 5);
    let old_budget = 50_000 + index * 1_000;
    let new_budget = 42_500 + index * 613;
    let retries = 2 + index % 4;
    let mut builder = Builder::new();
    builder.msg(
        "system",
        "You are a planning assistant. Track corrections exactly; later instructions override earlier ones. Negations are load-bearing.".to_string(),
    );
    builder.msg(
        "user",
        format!(
            "Plan the {sys} launch for {old_date} with a budget of {old_budget} euros and 12 engineers. The venue is {old_city}. {}",
            prose(&mut rng, 4)
        ),
    );
    builder.msg(
        "assistant",
        format!("Draft plan: launch {old_date}, {old_city}, 12 engineers, budget {old_budget} euros. {}", prose(&mut rng, 4)),
    );
    let negation = builder.fact(
        "negation",
        Severity::Critical,
        Position::Early,
        format!("the {sys} launch is NOT on {old_date}, it moved to {new_date}"),
        "the corrected launch date",
        new_date.clone(),
    );
    builder.msg(
        "user",
        format!("Correction: {negation}. Do not book anything before {}. {}", date_for(index, 3), prose(&mut rng, 4)),
    );
    builder.msg("assistant", format!("Updated: launch {new_date}. {}", prose(&mut rng, 4)));
    let budget_fact = builder.fact(
        "number",
        Severity::Critical,
        Position::Middle,
        format!("the {sys} budget is {new_budget} euros, not {old_budget}"),
        "the corrected budget in euros",
        new_budget.to_string(),
    );
    let city_fact = builder.fact(
        "negation",
        Severity::Major,
        Position::Middle,
        format!("the {sys} venue changed to {new_city}, not {old_city}"),
        "the corrected venue city",
        new_city.to_string(),
    );
    builder.msg(
        "user",
        format!("Also {budget_fact}, and we have 9 engineers, not 12. And {city_fact}. {}", prose(&mut rng, 4)),
    );
    builder.msg("assistant", format!("Noted: {new_budget} euros, 9 engineers, {new_city}. {}", prose(&mut rng, 4)));
    let order = builder.fact(
        "order",
        Severity::Critical,
        Position::Middle,
        format!("first freeze the {sys} API, then migrate the database, only then enable billing"),
        "the required sequence of the three launch steps",
        "freeze".to_string(),
    );
    builder.msg(
        "user",
        format!("Order matters: {order}. Never enable billing before the migration. {}", prose(&mut rng, 4)),
    );
    builder.msg("assistant", format!("Sequence locked. {}", prose(&mut rng, 3)));
    let limits = builder.fact(
        "number",
        Severity::Major,
        Position::Late,
        format!("at most {retries} retries and at least 2 confirmations for {sys}"),
        "the maximum retries and minimum confirmations",
        format!("{retries}"),
    );
    builder.msg(
        "user",
        format!("The limit is {limits}. Exactly 1 approver, never 0, never 2. {}", prose(&mut rng, 4)),
    );
    builder.msg("assistant", format!("Rules recorded. {}", prose(&mut rng, 3)));
    let german = builder.fact(
        "negation",
        Severity::Major,
        Position::Late,
        format!("Der {sys} Termin ist nicht am Montag, sondern am Dienstag um 14:30 Uhr"),
        "the corrected German appointment day and time",
        "Dienstag".to_string(),
    );
    builder.msg(
        "user",
        format!(
            "Persian note for the team: جلسه ساعت نه صبح برگزار می‌شود و گزارش نهایی باید تا پنجشنبه آماده باشد. Also German: {german}. {}",
            prose(&mut rng, 3)
        ),
    );
    builder.msg("assistant", format!("Verstanden: Dienstag 14:30 Uhr, nicht Montag. {}", prose(&mut rng, 3)));
    let mut services = Vec::new();
    for service in 0..32 {
        services.push(json!({
            "name": format!("{sys}-svc-{service}"),
            "replicas": 2,
            "resources": {"cpu": "500m", "memory": "512Mi", "limits": {"cpu": "1", "memory": "1Gi"}},
            "env": [{"name": "LOG_LEVEL", "value": "info"}, {"name": "REGION", "value": "eu-west"}],
            "health": {"path": "/healthz", "interval_seconds": 30, "timeout_seconds": 5}
        }));
    }
    let replica_service = format!("{sys}-svc-canary-{index}");
    services[17]["name"] = json!(replica_service.clone());
    services[17]["replicas"] = json!(7);
    builder.fact(
        "entity",
        Severity::Minor,
        Position::Late,
        replica_service.clone(),
        "the service with seven replicas",
        replica_service,
    );
    builder.tool_step(
        &format!("call_adv_{index}"),
        "read_file",
        json!({"path": format!("/srv/{sys}/services.json")}),
        None,
        serde_json::to_string_pretty(&json!({"services": services, "version": 3})).unwrap(),
    );
    builder.msg("assistant", format!("Service config reviewed. {}", prose(&mut rng, 3)));
    builder.trailing(&mut rng, 4);
    builder.finish(format!("adversarial-{index:02}"), "adversarial")
}

pub fn generate_corpus(seed: u64, items_per_shape: usize) -> Vec<Item> {
    let mut corpus = Vec::with_capacity(SHAPES.len() * items_per_shape);
    for index in 0..items_per_shape {
        corpus.push(tool_logs_item(seed, index));
        corpus.push(code_diffs_item(seed, index));
        corpus.push(json_item(seed, index));
        corpus.push(schemas_item(seed, index));
        corpus.push(prose_item(seed, index));
        corpus.push(rag_item(seed, index));
        corpus.push(long_session_item(seed, index));
        corpus.push(adversarial_item(seed, index));
    }
    corpus
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructuralOutcome {
    pub check: String,
    pub passed: bool,
    pub detail: String,
}

fn messages(body: &Value) -> Vec<Value> {
    body.get("messages")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default()
}

fn role_of(message: &Value) -> &str {
    message.get("role").and_then(|value| value.as_str()).unwrap_or("")
}

fn content_of(message: &Value) -> Option<&str> {
    message.get("content").and_then(|value| value.as_str())
}

fn outcome(check: &str, passed: bool, detail: String) -> StructuralOutcome {
    StructuralOutcome { check: check.to_string(), passed, detail }
}

pub fn structural_checks(original: &Value, compressed: &Value) -> Vec<StructuralOutcome> {
    let original_messages = messages(original);
    let compressed_messages = messages(compressed);
    let mut checks = Vec::new();
    checks.push(outcome(
        "messages-array",
        compressed.get("messages").is_some_and(Value::is_array),
        String::new(),
    ));
    checks.push(outcome(
        "message-count",
        original_messages.len() == compressed_messages.len(),
        format!("{} -> {}", original_messages.len(), compressed_messages.len()),
    ));
    let original_roles: Vec<&str> = original_messages.iter().map(role_of).collect();
    let compressed_roles: Vec<&str> = compressed_messages.iter().map(role_of).collect();
    checks.push(outcome(
        "role-sequence",
        original_roles == compressed_roles,
        format!("{} roles -> {} roles", original_roles.len(), compressed_roles.len()),
    ));
    let system = |items: &[Value]| {
        items
            .iter()
            .find(|message| role_of(message) == "system")
            .and_then(content_of)
            .map(str::to_string)
    };
    checks.push(outcome(
        "system-verbatim",
        system(&original_messages) == system(&compressed_messages),
        String::new(),
    ));
    let last_user = |items: &[Value]| {
        items
            .iter()
            .rev()
            .find(|message| role_of(message) == "user")
            .and_then(content_of)
            .map(str::to_string)
    };
    checks.push(outcome(
        "last-user-verbatim",
        last_user(&original_messages) == last_user(&compressed_messages),
        String::new(),
    ));
    let call_ids = |items: &[Value]| {
        let mut ids = Vec::new();
        for message in items {
            if let Some(calls) = message.get("tool_calls").and_then(|value| value.as_array()) {
                for call in calls {
                    ids.push(call.get("id").and_then(|value| value.as_str()).unwrap_or("").to_string());
                }
            }
        }
        ids.sort();
        ids
    };
    let result_ids = |items: &[Value]| {
        let mut ids: Vec<String> = items
            .iter()
            .filter(|message| role_of(message) == "tool")
            .map(|message| {
                message
                    .get("tool_call_id")
                    .and_then(|value| value.as_str())
                    .unwrap_or("")
                    .to_string()
            })
            .collect();
        ids.sort();
        ids
    };
    let original_calls = call_ids(&original_messages);
    let compressed_calls = call_ids(&compressed_messages);
    let compressed_results = result_ids(&compressed_messages);
    checks.push(outcome(
        "tool-pairing",
        original_calls == compressed_calls && compressed_calls == compressed_results,
        format!(
            "calls {} -> {}, results {}",
            original_calls.len(),
            compressed_calls.len(),
            compressed_results.len()
        ),
    ));
    let mut args_total = 0usize;
    let mut args_valid = 0usize;
    for message in &compressed_messages {
        if let Some(calls) = message.get("tool_calls").and_then(|value| value.as_array()) {
            for call in calls {
                args_total += 1;
                if let Some(arguments) = call.pointer("/function/arguments").and_then(|value| value.as_str()) {
                    if serde_json::from_str::<Value>(arguments).is_ok() {
                        args_valid += 1;
                    }
                }
            }
        }
    }
    checks.push(outcome(
        "tool-args-json",
        args_valid == args_total,
        format!("{args_valid}/{args_total} argument objects parse"),
    ));
    let tool_map = |body: &Value| {
        let mut map = BTreeMap::new();
        if let Some(tools) = body.get("tools").and_then(|value| value.as_array()) {
            for tool in tools {
                if let Some(name) = tool.pointer("/function/name").and_then(|value| value.as_str()) {
                    map.insert(name.to_string(), tool.clone());
                }
            }
        }
        map
    };
    let original_tools = tool_map(original);
    let compressed_tools = tool_map(compressed);
    let dropped: Vec<String> = original_tools
        .keys()
        .filter(|name| !compressed_tools.contains_key(*name))
        .cloned()
        .collect();
    checks.push(outcome(
        "tool-names-preserved",
        dropped.is_empty(),
        if dropped.is_empty() {
            format!("{} tools", original_tools.len())
        } else {
            format!("dropped {}", dropped.join(", "))
        },
    ));
    let mut required_ok = true;
    let mut required_detail = String::new();
    for (name, tool) in &original_tools {
        if let Some(surviving) = compressed_tools.get(name) {
            let before = tool.pointer("/function/parameters/required");
            let after = surviving.pointer("/function/parameters/required");
            if before != after {
                required_ok = false;
                required_detail = format!("required changed for {name}");
                break;
            }
        }
    }
    checks.push(outcome("tool-required-preserved", required_ok, required_detail));
    let fence_ok = compressed_messages.iter().all(|message| {
        content_of(message)
            .map(|content| content.matches("```").count() % 2 == 0)
            .unwrap_or(true)
    });
    checks.push(outcome("fence-balance", fence_ok, String::new()));
    let mut content_ok = original_messages.len() == compressed_messages.len();
    if content_ok {
        for (before, after) in original_messages.iter().zip(compressed_messages.iter()) {
            if let Some(text) = content_of(before) {
                if !text.is_empty() && content_of(after).is_none_or(|value| value.is_empty()) {
                    content_ok = false;
                    break;
                }
            }
        }
    }
    checks.push(outcome("content-not-emptied", content_ok, String::new()));
    let original_tokens = estimate_body_tokens(original);
    let compressed_tokens = estimate_body_tokens(compressed);
    checks.push(outcome(
        "no-token-growth",
        compressed_tokens <= original_tokens,
        format!("{original_tokens} -> {compressed_tokens} est. tokens"),
    ));
    checks
}

#[derive(Debug, Clone)]
pub struct ItemResult {
    pub item_index: usize,
    pub preset: &'static str,
    pub original_tokens: i64,
    pub compressed_tokens: i64,
    pub original_bytes: usize,
    pub compressed_bytes: usize,
    pub fact_hits: Vec<bool>,
    pub structural: Vec<StructuralOutcome>,
    pub latency_ms: f64,
}

#[derive(Debug, Clone)]
pub struct AuditResults {
    pub seed: u64,
    pub items_per_shape: usize,
    pub corpus: Vec<Item>,
    pub rows: Vec<ItemResult>,
}

pub fn run_audit(seed: u64, items_per_shape: usize) -> AuditResults {
    let corpus = generate_corpus(seed, items_per_shape);
    let mut rows = Vec::with_capacity(corpus.len() * PRESETS.len());
    for (item_index, item) in corpus.iter().enumerate() {
        let original_tokens = estimate_body_tokens(&item.body);
        let original_bytes = serde_json::to_string(&item.body).unwrap().len();
        for preset in PRESETS {
            let started = Instant::now();
            let compressed = apply_preset(&item.body, preset);
            let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
            let serialized = serde_json::to_string(&compressed).unwrap();
            let haystack = normalize_whitespace(&transcript(&compressed));
            let fact_hits = item
                .facts
                .iter()
                .map(|fact| haystack.contains(&normalize_whitespace(&fact.needle)))
                .collect();
            let mut structural = structural_checks(&item.body, &compressed);
            let repeated = apply_preset(&item.body, preset);
            structural.push(outcome("deterministic", repeated == compressed, String::new()));
            let second_pass = apply_preset(&compressed, preset);
            structural.push(outcome(
                "idempotent",
                second_pass == compressed,
                if second_pass == compressed {
                    String::new()
                } else {
                    format!(
                        "second pass {} -> {} est. tokens",
                        estimate_body_tokens(&compressed),
                        estimate_body_tokens(&second_pass)
                    )
                },
            ));
            rows.push(ItemResult {
                item_index,
                preset: preset.name,
                original_tokens,
                compressed_tokens: estimate_body_tokens(&compressed),
                original_bytes,
                compressed_bytes: serialized.len(),
                fact_hits,
                structural,
                latency_ms,
            });
        }
    }
    AuditResults { seed, items_per_shape, corpus, rows }
}

pub fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn wilson_interval(hits: usize, total: usize) -> (f64, f64) {
    if total == 0 {
        return (0.0, 0.0);
    }
    let z = 1.959_964f64;
    let n = total as f64;
    let p = hits as f64 / n;
    let denominator = 1.0 + z * z / n;
    let centre = (p + z * z / (2.0 * n)) / denominator;
    let margin = z * ((p * (1.0 - p) + z * z / (4.0 * n)) / n).sqrt() / denominator;
    let low = if hits == 0 { 0.0 } else { (centre - margin).clamp(0.0, 1.0) };
    let high = if hits == total { 1.0 } else { (centre + margin).clamp(0.0, 1.0) };
    (low, high)
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Tally {
    pub hits: usize,
    pub total: usize,
    pub weighted_hits: u64,
    pub weighted_total: u64,
}

impl Tally {
    pub fn add(&mut self, hit: bool, severity: Severity) {
        self.total += 1;
        self.weighted_total += severity.weight();
        if hit {
            self.hits += 1;
            self.weighted_hits += severity.weight();
        }
    }
    pub fn rate(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.hits as f64 / self.total as f64
        }
    }
    pub fn weighted_rate(&self) -> f64 {
        if self.weighted_total == 0 {
            0.0
        } else {
            self.weighted_hits as f64 / self.weighted_total as f64
        }
    }
}

pub fn tally_where<F>(results: &AuditResults, include: F) -> Tally
where
    F: Fn(&Item, &ItemResult, &Fact) -> bool,
{
    let mut tally = Tally::default();
    for row in &results.rows {
        let item = &results.corpus[row.item_index];
        for (fact, hit) in item.facts.iter().zip(row.fact_hits.iter()) {
            if include(item, row, fact) {
                tally.add(*hit, fact.severity);
            }
        }
    }
    tally
}

pub fn transcript(body: &Value) -> String {
    let mut out = String::new();
    if let Some(tools) = body.get("tools") {
        out.push_str(&format!("[tools] {}\n", serde_json::to_string(tools).unwrap()));
    }
    for message in messages(body) {
        let role = role_of(&message);
        if let Some(content) = content_of(&message) {
            out.push_str(&format!("[{role}] {content}\n"));
        }
        if let Some(reasoning) = message.get("reasoning_content").and_then(|value| value.as_str()) {
            out.push_str(&format!("[{role} reasoning] {reasoning}\n"));
        }
        if let Some(calls) = message.get("tool_calls").and_then(|value| value.as_array()) {
            for call in calls {
                let name = call.pointer("/function/name").and_then(|value| value.as_str()).unwrap_or("?");
                let arguments = call
                    .pointer("/function/arguments")
                    .and_then(|value| value.as_str())
                    .unwrap_or("");
                out.push_str(&format!("[{role} tool_call {name}] {arguments}\n"));
            }
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CfExpect {
    pub needle: String,
    pub class: String,
    pub severity: Severity,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CfProbe {
    pub probe_id: String,
    pub item_id: String,
    pub shape: String,
    pub preset: String,
    pub profile: Option<String>,
    pub estimated_tokens: i64,
    pub estimated_neurons: u64,
    pub context: String,
    pub question: String,
    pub expect: Vec<CfExpect>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CfProbePlan {
    pub model: String,
    pub max_neurons: u64,
    pub estimated_neurons: u64,
    pub stop_rule: String,
    pub probes: Vec<CfProbe>,
}

pub fn estimated_neurons(estimated_tokens: i64) -> u64 {
    15 + ((estimated_tokens.max(0) as f64) * 0.007).ceil() as u64
}

const CF_SHAPE_PRIORITY: [&str; 8] = [
    "schemas",
    "tool-logs",
    "adversarial",
    "json",
    "code-diffs",
    "long-sessions",
    "rag",
    "prose",
];

pub fn cf_probe_plan(
    results: &AuditResults,
    max_neurons: u64,
    preset_names: &[&str],
) -> CfProbePlan {
    let selected_presets: Vec<Preset> = PRESETS
        .iter()
        .copied()
        .filter(|preset| {
            preset_names.is_empty()
                || preset_names.iter().any(|name| name.eq_ignore_ascii_case(preset.name))
        })
        .collect();
    let mut items_by_shape: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, item) in results.corpus.iter().enumerate() {
        items_by_shape.entry(item.shape).or_default().push(index);
    }
    for indices in items_by_shape.values_mut() {
        indices.sort_by_key(|index| estimate_body_tokens(&results.corpus[*index].body));
    }
    let mut probes = Vec::new();
    let mut estimated_total = 0u64;
    let mut round = 0usize;
    loop {
        let mut added_in_round = false;
        for shape in CF_SHAPE_PRIORITY {
            let Some(indices) = items_by_shape.get(shape) else {
                continue;
            };
            let Some(item_index) = indices.get(round) else {
                continue;
            };
            let item = &results.corpus[*item_index];
            let mut bundle = Vec::new();
            let mut bundle_estimate = 0u64;
            for preset in &selected_presets {
                let compressed = apply_preset(&item.body, *preset);
                let tokens = estimate_body_tokens(&compressed);
                let estimate = estimated_neurons(tokens);
                bundle_estimate += estimate;
                bundle.push(CfProbe {
                    probe_id: format!("{}:{}", item.id, preset.name.to_lowercase()),
                    item_id: item.id.clone(),
                    shape: item.shape.to_string(),
                    preset: preset.name.to_string(),
                    profile: preset.profile.map(str::to_string),
                    estimated_tokens: tokens,
                    estimated_neurons: estimate,
                    context: transcript(&compressed),
                    question: item.question.clone(),
                    expect: item
                        .facts
                        .iter()
                        .map(|fact| CfExpect {
                            needle: fact.expect.clone(),
                            class: fact.class.clone(),
                            severity: fact.severity,
                        })
                        .collect(),
                });
            }
            if estimated_total + bundle_estimate <= max_neurons {
                estimated_total += bundle_estimate;
                probes.extend(bundle);
                added_in_round = true;
            }
        }
        round += 1;
        if !added_in_round || round >= results.items_per_shape {
            break;
        }
    }
    CfProbePlan {
        model: "@cf/zai-org/glm-4.7-flash".to_string(),
        max_neurons,
        estimated_neurons: estimated_total,
        stop_rule: "Sum result.usage.neurons after every call; stop before starting a call that would exceed max_neurons, and record partial results as partial.".to_string(),
        probes,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CfProbeResult {
    pub probe_id: String,
    pub item_id: String,
    pub shape: String,
    pub preset: String,
    pub neurons: f64,
    pub expect_hits: usize,
    pub expect_total: usize,
    pub answer: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CfResults {
    pub model: String,
    pub max_neurons: u64,
    pub spent_neurons: f64,
    pub complete: bool,
    #[serde(default)]
    pub note: String,
    pub results: Vec<CfProbeResult>,
}

pub fn parse_cf_results(text: &str) -> Result<CfResults, String> {
    serde_json::from_str(text).map_err(|error| error.to_string())
}

fn percent(rate: f64) -> String {
    format!("{:.1}%", rate * 100.0)
}

fn tally_cell(tally: Tally) -> String {
    let (low, high) = wilson_interval(tally.hits, tally.total);
    format!(
        "{} ({}/{}, 95% Wilson {}-{})",
        percent(tally.rate()),
        tally.hits,
        tally.total,
        percent(low),
        percent(high)
    )
}

fn reduction_cell(original: i64, compressed: i64) -> String {
    if original <= 0 {
        return "0.0%".to_string();
    }
    format!("{:.1}%", (original - compressed) as f64 / original as f64 * 100.0)
}

fn median(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|left, right| left.partial_cmp(right).unwrap());
    values[values.len() / 2]
}

fn token_sums<F>(results: &AuditResults, include: F) -> (i64, i64, usize, usize)
where
    F: Fn(&Item, &ItemResult) -> bool,
{
    let mut original = 0i64;
    let mut compressed = 0i64;
    let mut original_bytes = 0usize;
    let mut compressed_bytes = 0usize;
    for row in &results.rows {
        let item = &results.corpus[row.item_index];
        if include(item, row) {
            original += row.original_tokens;
            compressed += row.compressed_tokens;
            original_bytes += row.original_bytes;
            compressed_bytes += row.compressed_bytes;
        }
    }
    (original, compressed, original_bytes, compressed_bytes)
}

fn structural_failures<F>(results: &AuditResults, include: F) -> (usize, usize)
where
    F: Fn(&Item, &ItemResult) -> bool,
{
    let mut failed = 0usize;
    let mut total = 0usize;
    for row in &results.rows {
        let item = &results.corpus[row.item_index];
        if include(item, row) {
            total += row.structural.len();
            failed += row.structural.iter().filter(|check| !check.passed).count();
        }
    }
    (failed, total)
}

pub fn render_report(results: &AuditResults, cf_results: Option<&CfResults>) -> String {
    let mut out = String::new();
    let total_facts: usize = results.corpus.iter().map(|item| item.facts.len()).sum();
    let corpus_tokens: i64 = results
        .corpus
        .iter()
        .map(|item| estimate_body_tokens(&item.body))
        .sum();
    out.push_str("# Compression fidelity re-audit\n\n");
    out.push_str(&format!(
        "Deterministic synthetic corpus: {} items ({} per shape x {} shapes), {} severity-tagged facts, {} estimated tokens across item bodies. Seed `{}`. Generated by `cargo run --release -j2 --example compression_fidelity`. This is a data-first re-audit: no preset is dropped or renamed on the basis of this report, and the dashboard name **Strong** is kept.\n\n",
        results.corpus.len(),
        results.items_per_shape,
        SHAPES.len(),
        total_facts,
        corpus_tokens,
        results.seed
    ));
    out.push_str("## Method\n\n");
    out.push_str("- Layer 1, structural: message count and role sequence, system and last-user verbatim, tool call/result pairing, tool argument JSON validity, tool names and required fields preserved, code fence balance, content not emptied, no estimated-token growth, determinism, and idempotence on a second application.\n");
    out.push_str("- Layer 2, facts: whitespace-normalized exact-substring preservation of severity-tagged facts (critical weight 5, major 2, minor 1 for the weighted column only). Whitespace collapse alone never counts as a miss; indentation-only code damage would also pass, which the structural checks only partly cover. Every rate is shown with its n and a 95% Wilson interval. Exact substring is a floor for prose and exact for ids, numbers, dates, code and schema names; a paraphrase that keeps meaning still counts as a miss here.\n");
    out.push_str("- Items within a shape are seeded variants of shared templates, so facts are not fully independent observations: a systematic transform effect repeats across variants. Wilson intervals therefore describe fact-level precision, not template-level certainty, and the per-shape tables matter more than small overall differences.\n");
    out.push_str("- Layer 3, model QA: optional Cloudflare Workers AI probes exported by the same tool under an explicit neuron cap. The model answers questions about the compressed context; expected exact values are substring-scored. Planning estimates never govern spend: the runner sums actual `usage.neurons` after every call and stops at the cap.\n");
    out.push_str("- Tokens use the repo estimator over the whole serialized body, so reductions are comparable within this report and approximate in absolute terms. Latency is the median single application per item on the machine that generated the report.\n");
    out.push_str("- The corpus is synthetic and contains no secrets, credentials, production hosts or real user content. Facts sit early, middle and late, with trailing turns after the main content so recent-turn protection does not hide history loss.\n");
    out.push_str("- Machine-readable companions: `--manifest <path>` exports the corpus manifest (seed, source, per-item shape and fact counts) and `--results-json <path>` exports schema-versioned per-preset and per-shape aggregates, so UI copy can cite corpus version and n instead of copying numbers by hand.\n\n");
    out.push_str("## Preset mapping under audit\n\n");
    out.push_str("| Preset | Dashboard setting | Harness application |\n|---|---|---|\n");
    for preset in PRESETS {
        let harness = match preset.profile {
            Some(profile) => format!("enabled, mode lrc, lrc_profile={profile}, header `lrc`"),
            None => "disabled, no header".to_string(),
        };
        out.push_str(&format!("| {} | {} | {} |\n", preset.name, preset.dashboard, harness));
    }
    out.push_str("\nStrong therefore means the LRC `aggressive` profile in this audit, exactly as the dashboard preset wires it today. The name is not being changed.\n\n");
    out.push_str("## Corpus by shape\n\n");
    out.push_str("| Shape | Items | Facts | Critical | Major | Minor | Est. tokens | Median item tokens |\n|---|---:|---:|---:|---:|---:|---:|---:|\n");
    for shape in SHAPES {
        let items: Vec<&Item> = results.corpus.iter().filter(|item| item.shape == shape).collect();
        let facts: Vec<&Fact> = items.iter().flat_map(|item| item.facts.iter()).collect();
        let count = |severity: Severity| facts.iter().filter(|fact| fact.severity == severity).count();
        let mut sizes: Vec<f64> = items
            .iter()
            .map(|item| estimate_body_tokens(&item.body) as f64)
            .collect();
        let tokens: i64 = items.iter().map(|item| estimate_body_tokens(&item.body)).sum();
        out.push_str(&format!(
            "| {shape} | {} | {} | {} | {} | {} | {tokens} | {:.0} |\n",
            items.len(),
            facts.len(),
            count(Severity::Critical),
            count(Severity::Major),
            count(Severity::Minor),
            median(&mut sizes)
        ));
    }
    out.push_str("\n## Overall by preset\n\n");
    out.push_str("| Preset | Est. tokens | Reduction | Wire bytes | Facts preserved | Critical+major | Weighted | Critical facts | Structural failures | Median ms/item |\n|---|---:|---:|---:|---|---|---:|---|---:|---:|\n");
    for preset in PRESETS {
        let (original, compressed, original_bytes, compressed_bytes) =
            token_sums(results, |_, row| row.preset == preset.name);
        let tally = tally_where(results, |_, row, _| row.preset == preset.name);
        let critical = tally_where(results, |_, row, fact| {
            row.preset == preset.name && fact.severity == Severity::Critical
        });
        let critical_major = tally_where(results, |_, row, fact| {
            row.preset == preset.name && fact.severity != Severity::Minor
        });
        let (failed, total) = structural_failures(results, |_, row| row.preset == preset.name);
        let mut latencies: Vec<f64> = results
            .rows
            .iter()
            .filter(|row| row.preset == preset.name)
            .map(|row| row.latency_ms)
            .collect();
        out.push_str(&format!(
            "| {} | {original} -> {compressed} | {} | {original_bytes} -> {compressed_bytes} | {} | {} | {} | {} | {failed}/{total} | {:.2} |\n",
            preset.name,
            reduction_cell(original, compressed),
            tally_cell(tally),
            tally_cell(critical_major),
            percent(tally.weighted_rate()),
            tally_cell(critical),
            median(&mut latencies)
        ));
    }
    out.push_str("\n## Per-shape results by preset\n");
    for shape in SHAPES {
        out.push_str(&format!("\n### {shape}\n\n"));
        out.push_str("| Preset | Est. tokens | Reduction | Facts preserved | Critical facts | Structural failures |\n|---|---:|---:|---|---|---:|\n");
        for preset in PRESETS {
            let (original, compressed, _, _) = token_sums(results, |item, row| {
                item.shape == shape && row.preset == preset.name
            });
            let tally = tally_where(results, |item, row, _| {
                item.shape == shape && row.preset == preset.name
            });
            let critical = tally_where(results, |item, row, fact| {
                item.shape == shape
                    && row.preset == preset.name
                    && fact.severity == Severity::Critical
            });
            let (failed, total) = structural_failures(results, |item, row| {
                item.shape == shape && row.preset == preset.name
            });
            out.push_str(&format!(
                "| {} | {original} -> {compressed} | {} | {} | {} | {failed}/{total} |\n",
                preset.name,
                reduction_cell(original, compressed),
                tally_cell(tally),
                tally_cell(critical)
            ));
        }
    }
    out.push_str("\n## Facts by severity\n\n");
    out.push_str("| Preset | Critical | Major | Minor |\n|---|---|---|---|\n");
    for preset in PRESETS {
        let cells: Vec<String> = [Severity::Critical, Severity::Major, Severity::Minor]
            .iter()
            .map(|severity| {
                tally_cell(tally_where(results, |_, row, fact| {
                    row.preset == preset.name && fact.severity == *severity
                }))
            })
            .collect();
        out.push_str(&format!("| {} | {} |\n", preset.name, cells.join(" | ")));
    }
    out.push_str("\n## Facts by position\n\n");
    out.push_str("| Preset | Early | Middle | Late |\n|---|---|---|---|\n");
    for preset in PRESETS {
        let cells: Vec<String> = [Position::Early, Position::Middle, Position::Late]
            .iter()
            .map(|position| {
                tally_cell(tally_where(results, |_, row, fact| {
                    row.preset == preset.name && fact.position == *position
                }))
            })
            .collect();
        out.push_str(&format!("| {} | {} |\n", preset.name, cells.join(" | ")));
    }
    let mut classes: Vec<String> = Vec::new();
    for item in &results.corpus {
        for fact in &item.facts {
            if !classes.contains(&fact.class) {
                classes.push(fact.class.clone());
            }
        }
    }
    classes.sort();
    out.push_str("\n## Facts by class\n\n");
    out.push_str("| Class |");
    for preset in PRESETS {
        out.push_str(&format!(" {} |", preset.name));
    }
    out.push_str("\n|---|");
    for _ in PRESETS {
        out.push_str("---|");
    }
    out.push('\n');
    for class in &classes {
        out.push_str(&format!("| {class} |"));
        for preset in PRESETS {
            let tally = tally_where(results, |_, row, fact| {
                row.preset == preset.name && &fact.class == class
            });
            out.push_str(&format!(" {} |", tally_cell(tally)));
        }
        out.push('\n');
    }
    out.push_str("\n## Layer 1 structural checks\n\n");
    let mut check_names: Vec<String> = Vec::new();
    for row in &results.rows {
        for check in &row.structural {
            if !check_names.contains(&check.check) {
                check_names.push(check.check.clone());
            }
        }
    }
    out.push_str("| Check |");
    for preset in PRESETS {
        out.push_str(&format!(" {} |", preset.name));
    }
    out.push_str("\n|---|");
    for _ in PRESETS {
        out.push_str("---|");
    }
    out.push('\n');
    for check_name in &check_names {
        out.push_str(&format!("| {check_name} |"));
        for preset in PRESETS {
            let mut passed = 0usize;
            let mut total = 0usize;
            for row in results.rows.iter().filter(|row| row.preset == preset.name) {
                for check in row.structural.iter().filter(|check| &check.check == check_name) {
                    total += 1;
                    if check.passed {
                        passed += 1;
                    }
                }
            }
            out.push_str(&format!(" {passed}/{total} |"));
        }
        out.push('\n');
    }
    out.push_str("\n### Structural failures\n\n");
    let mut failures: Vec<String> = Vec::new();
    for row in &results.rows {
        let item = &results.corpus[row.item_index];
        for check in row.structural.iter().filter(|check| !check.passed) {
            failures.push(format!(
                "- {} / {} / {}: {}",
                item.id, row.preset, check.check, check.detail
            ));
        }
    }
    if failures.is_empty() {
        out.push_str("None.\n");
    } else {
        for failure in failures.iter().take(80) {
            out.push_str(failure);
            out.push('\n');
        }
        if failures.len() > 80 {
            out.push_str(&format!(
                "- and {} more structural failures not listed individually.\n",
                failures.len() - 80
            ));
        }
    }
    out.push_str("\n## Worst items by fact preservation\n\n");
    out.push_str("Non-Off rows with the lowest fact preservation, for follow-up inspection. Ties keep corpus order.\n\n");
    out.push_str("| Item | Shape | Preset | Facts | Reduction | Missed critical/major facts |\n|---|---|---|---|---:|---|\n");
    let mut worst: Vec<&ItemResult> = results
        .rows
        .iter()
        .filter(|row| row.preset != "Off")
        .collect();
    worst.sort_by(|left, right| {
        let left_rate = left.fact_hits.iter().filter(|hit| **hit).count() as f64
            / left.fact_hits.len().max(1) as f64;
        let right_rate = right.fact_hits.iter().filter(|hit| **hit).count() as f64
            / right.fact_hits.len().max(1) as f64;
        left_rate
            .partial_cmp(&right_rate)
            .unwrap()
            .then(left.item_index.cmp(&right.item_index))
    });
    for row in worst.iter().take(15) {
        let item = &results.corpus[row.item_index];
        let hits = row.fact_hits.iter().filter(|hit| **hit).count();
        let missed: Vec<String> = item
            .facts
            .iter()
            .zip(row.fact_hits.iter())
            .filter(|(fact, hit)| !**hit && fact.severity != Severity::Minor)
            .map(|(fact, _)| format!("{}:{}", fact.severity.as_str(), fact.class))
            .collect();
        out.push_str(&format!(
            "| {} | {} | {} | {hits}/{} | {} | {} |\n",
            item.id,
            item.shape,
            row.preset,
            row.fact_hits.len(),
            reduction_cell(row.original_tokens, row.compressed_tokens),
            if missed.is_empty() { "-".to_string() } else { missed.join(", ") }
        ));
    }
    out.push_str("\n## Layer 3 Cloudflare model QA\n\n");
    match cf_results {
        Some(cf) => {
            out.push_str(&format!(
                "Model `{}`. Neuron cap {}, actual spend {:.0} neurons, complete: {}. Scores are expected exact values found in the model answer; small n, so read the Wilson intervals, not only the point rates. Probe items are the smallest item of each selected shape, shapes prioritized where presets diverge or semantics are fragile (schemas, tool-logs, adversarial, json first), so this layer is a paired spot check, not a shape census.{}\n\n",
                cf.model,
                cf.max_neurons,
                cf.spent_neurons,
                cf.complete,
                if cf.note.is_empty() { String::new() } else { format!(" {}", cf.note) }
            ));
            out.push_str("| Preset | Probes | Expected values in answers | Neurons |\n|---|---:|---|---:|\n");
            for preset in PRESETS {
                let rows: Vec<&CfProbeResult> = cf
                    .results
                    .iter()
                    .filter(|row| row.preset == preset.name)
                    .collect();
                if rows.is_empty() {
                    continue;
                }
                let hits: usize = rows.iter().map(|row| row.expect_hits).sum();
                let total: usize = rows.iter().map(|row| row.expect_total).sum();
                let neurons: f64 = rows.iter().map(|row| row.neurons).sum();
                let (low, high) = wilson_interval(hits, total);
                out.push_str(&format!(
                    "| {} | {} | {} ({hits}/{total}, 95% Wilson {}-{}) | {neurons:.0} |\n",
                    preset.name,
                    rows.len(),
                    percent(if total == 0 { 0.0 } else { hits as f64 / total as f64 }),
                    percent(low),
                    percent(high)
                ));
            }
            out.push_str("\n| Probe | Shape | Preset | Score | Neurons |\n|---|---|---|---|---:|\n");
            for row in &cf.results {
                out.push_str(&format!(
                    "| {} | {} | {} | {}/{} | {:.0} |\n",
                    row.probe_id, row.shape, row.preset, row.expect_hits, row.expect_total, row.neurons
                ));
            }
        }
        None => {
            let plan = cf_probe_plan(results, DEFAULT_CF_MAX_NEURONS, &[]);
            out.push_str(&format!(
                "Not run in this report. Export paired probes with `--cf-probes <path> --cf-max-neurons {}`: at the default cap the planner selects {} probes (whole items across all five presets, shapes in rotation, smallest items first) with a planning estimate of {} neurons for model `{}`. The estimate is deliberately not a spend guarantee; a runner must sum actual `usage.neurons`, stop at the cap, and mark partial results partial. Merge a finished run back into this report with `--cf-results <path>`.\n",
                DEFAULT_CF_MAX_NEURONS,
                plan.probes.len(),
                plan.estimated_neurons,
                plan.model
            ));
        }
    }
    out.push_str("\n## Decision status\n\n");
    out.push_str("Data first. This report does not drop, rename or rewire any preset, and Strong keeps its name. Any later preset change needs the per-shape and critical-fact tables above, the structural failure list, Layer 3 evidence at a stated neuron cap, and cross-review of the harness itself for corpus bias before the numbers are treated as a verdict.\n");
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestItem {
    pub id: String,
    pub shape: String,
    pub facts: usize,
    pub critical: usize,
    pub major: usize,
    pub minor: usize,
    pub estimated_tokens: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorpusManifest {
    pub schema_version: u32,
    pub seed: u64,
    pub items_per_shape: usize,
    pub generator: String,
    pub source: String,
    pub license: String,
    pub items: Vec<ManifestItem>,
}

pub fn corpus_manifest(results: &AuditResults) -> CorpusManifest {
    CorpusManifest {
        schema_version: 1,
        seed: results.seed,
        items_per_shape: results.items_per_shape,
        generator: "examples/compression_fidelity/fidelity.rs generate_corpus".to_string(),
        source: "deterministic in-repo synthetic templates; no production prompts, no external datasets, no secrets".to_string(),
        license: "repository license (MIT); synthetic content".to_string(),
        items: results
            .corpus
            .iter()
            .map(|item| ManifestItem {
                id: item.id.clone(),
                shape: item.shape.to_string(),
                facts: item.facts.len(),
                critical: item.facts.iter().filter(|fact| fact.severity == Severity::Critical).count(),
                major: item.facts.iter().filter(|fact| fact.severity == Severity::Major).count(),
                minor: item.facts.iter().filter(|fact| fact.severity == Severity::Minor).count(),
                estimated_tokens: estimate_body_tokens(&item.body),
            })
            .collect(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TallyJson {
    pub hits: usize,
    pub total: usize,
    pub rate: f64,
    pub wilson_low: f64,
    pub wilson_high: f64,
}

impl From<Tally> for TallyJson {
    fn from(tally: Tally) -> Self {
        let (wilson_low, wilson_high) = wilson_interval(tally.hits, tally.total);
        Self {
            hits: tally.hits,
            total: tally.total,
            rate: tally.rate(),
            wilson_low,
            wilson_high,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresetSummary {
    pub preset: String,
    pub profile: Option<String>,
    pub shape: Option<String>,
    pub original_tokens: i64,
    pub compressed_tokens: i64,
    pub reduction_rate: f64,
    pub facts: TallyJson,
    pub critical_major: TallyJson,
    pub critical: TallyJson,
    pub structural_failures: usize,
    pub structural_total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResultsJson {
    pub schema_version: u32,
    pub seed: u64,
    pub items_per_shape: usize,
    pub item_count: usize,
    pub fact_count: usize,
    pub overall: Vec<PresetSummary>,
    pub per_shape: Vec<PresetSummary>,
}

fn preset_summary(results: &AuditResults, preset: Preset, shape: Option<&str>) -> PresetSummary {
    let in_scope = |item: &Item, row: &ItemResult| {
        row.preset == preset.name && shape.is_none_or(|value| item.shape == value)
    };
    let (original, compressed, _, _) = token_sums(results, in_scope);
    let (failed, total) = structural_failures(results, in_scope);
    PresetSummary {
        preset: preset.name.to_string(),
        profile: preset.profile.map(str::to_string),
        shape: shape.map(str::to_string),
        original_tokens: original,
        compressed_tokens: compressed,
        reduction_rate: if original > 0 {
            (original - compressed) as f64 / original as f64
        } else {
            0.0
        },
        facts: tally_where(results, |item, row, _| in_scope(item, row)).into(),
        critical_major: tally_where(results, |item, row, fact| {
            in_scope(item, row) && fact.severity != Severity::Minor
        })
        .into(),
        critical: tally_where(results, |item, row, fact| {
            in_scope(item, row) && fact.severity == Severity::Critical
        })
        .into(),
        structural_failures: failed,
        structural_total: total,
    }
}

pub fn results_json(results: &AuditResults) -> ResultsJson {
    ResultsJson {
        schema_version: 1,
        seed: results.seed,
        items_per_shape: results.items_per_shape,
        item_count: results.corpus.len(),
        fact_count: results.corpus.iter().map(|item| item.facts.len()).sum(),
        overall: PRESETS
            .iter()
            .map(|preset| preset_summary(results, *preset, None))
            .collect(),
        per_shape: SHAPES
            .iter()
            .flat_map(|shape| {
                PRESETS
                    .iter()
                    .map(move |preset| preset_summary(results, *preset, Some(shape)))
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corpus_is_deterministic_balanced_and_fact_complete() {
        let first = generate_corpus(DEFAULT_SEED, DEFAULT_ITEMS_PER_SHAPE);
        let second = generate_corpus(DEFAULT_SEED, DEFAULT_ITEMS_PER_SHAPE);
        assert_eq!(first.len(), 160);
        assert_eq!(first.len(), second.len());
        for (left, right) in first.iter().zip(second.iter()) {
            assert_eq!(left.id, right.id);
            assert_eq!(left.body, right.body);
            assert_eq!(left.facts.len(), right.facts.len());
        }
        for shape in SHAPES {
            assert_eq!(first.iter().filter(|item| item.shape == shape).count(), 20, "{shape}");
        }
        let mut ids: Vec<&str> = first.iter().map(|item| item.id.as_str()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), first.len());
        for item in &first {
            assert!(item.facts.len() >= 4, "{} has too few facts", item.id);
            let serialized = normalize_whitespace(&transcript(&item.body));
            for fact in &item.facts {
                assert!(serialized.contains(&normalize_whitespace(&fact.needle)), "{} missing {:?}", item.id, fact.needle);
                assert!(!item.question.contains(&fact.expect) || fact.expect.len() < 4, "{} question leaks {:?}", item.id, fact.expect);
            }
            for forbidden in ["sk-", "Bearer ", "password", "api_key", "BEGIN PRIVATE"] {
                assert!(!serialized.contains(forbidden), "{} contains {forbidden}", item.id);
            }
        }
    }

    #[test]
    fn preset_mapping_keeps_strong_name_and_profile() {
        let names: Vec<&str> = PRESETS.iter().map(|preset| preset.name).collect();
        assert_eq!(names, ["Off", "Safe", "Balanced", "Strong", "Max"]);
        assert_eq!(preset_by_name("strong").unwrap().profile, Some("aggressive"));
        assert_eq!(preset_by_name("Safe").unwrap().profile, Some("conservative"));
        assert_eq!(preset_by_name("Balanced").unwrap().profile, Some("balanced"));
        assert_eq!(preset_by_name("Max").unwrap().profile, Some("extreme"));
        assert_eq!(preset_by_name("Off").unwrap().profile, None);
    }

    #[test]
    fn off_preset_is_identity() {
        let corpus = generate_corpus(DEFAULT_SEED, 2);
        let off = preset_by_name("Off").unwrap();
        for item in &corpus {
            assert_eq!(apply_preset(&item.body, off), item.body, "{}", item.id);
        }
    }

    #[test]
    fn wilson_interval_matches_known_values() {
        let (low, high) = wilson_interval(50, 100);
        assert!((low - 0.4038).abs() < 0.001, "{low}");
        assert!((high - 0.5962).abs() < 0.001, "{high}");
        let (low, high) = wilson_interval(0, 10);
        assert_eq!(low, 0.0);
        assert!((high - 0.2775).abs() < 0.001, "{high}");
        let (low, high) = wilson_interval(10, 10);
        assert!((low - 0.7225).abs() < 0.001, "{low}");
        assert_eq!(high, 1.0);
        assert_eq!(wilson_interval(0, 0), (0.0, 0.0));
    }

    #[test]
    fn structural_checks_catch_pairing_tool_and_last_user_damage() {
        let corpus = generate_corpus(DEFAULT_SEED, 1);
        let item = corpus.iter().find(|item| item.shape == "schemas").unwrap();
        let mut damaged = item.body.clone();
        let messages = damaged.get_mut("messages").and_then(|value| value.as_array_mut()).unwrap();
        let last = messages.len() - 1;
        messages[last]["content"] = json!("changed final instruction");
        let tools = damaged.get_mut("tools").and_then(|value| value.as_array_mut()).unwrap();
        tools.pop();
        let checks = structural_checks(&item.body, &damaged);
        let failed: Vec<&str> = checks
            .iter()
            .filter(|check| !check.passed)
            .map(|check| check.check.as_str())
            .collect();
        assert!(failed.contains(&"last-user-verbatim"), "{failed:?}");
        assert!(failed.contains(&"tool-names-preserved"), "{failed:?}");

        let logs = corpus.iter().find(|item| item.shape == "tool-logs").unwrap();
        let mut unpaired = logs.body.clone();
        let messages = unpaired.get_mut("messages").and_then(|value| value.as_array_mut()).unwrap();
        for message in messages.iter_mut() {
            if role_of(message) == "tool" {
                message["tool_call_id"] = json!("call_missing");
                break;
            }
        }
        let checks = structural_checks(&logs.body, &unpaired);
        assert!(checks.iter().any(|check| check.check == "tool-pairing" && !check.passed));
    }

    #[test]
    fn small_audit_and_report_cover_every_shape_and_preset() {
        let results = run_audit(DEFAULT_SEED, 2);
        assert_eq!(results.corpus.len(), 16);
        assert_eq!(results.rows.len(), 80);
        let off = tally_where(&results, |_, row, _| row.preset == "Off");
        assert_eq!(off.hits, off.total);
        let report = render_report(&results, None);
        for shape in SHAPES {
            assert!(report.contains(&format!("### {shape}")), "missing {shape}");
        }
        for preset in PRESETS {
            assert!(report.contains(preset.name), "missing {}", preset.name);
        }
        assert!(report.contains("95% Wilson"));
        assert!(report.contains("no preset is dropped"));
        assert!(report.contains("Strong keeps its name"));
    }

    #[test]
    fn cf_probe_plan_respects_cap_and_pairs_presets() {
        let results = run_audit(DEFAULT_SEED, 3);
        let plan = cf_probe_plan(&results, DEFAULT_CF_MAX_NEURONS, &[]);
        assert!(plan.estimated_neurons <= DEFAULT_CF_MAX_NEURONS);
        assert!(!plan.probes.is_empty());
        assert_eq!(plan.probes.len() % PRESETS.len(), 0);
        let mut by_item: HashMap<&str, usize> = HashMap::new();
        for probe in &plan.probes {
            *by_item.entry(probe.item_id.as_str()).or_default() += 1;
            assert!(!probe.context.is_empty());
            assert!(!probe.expect.is_empty());
        }
        assert!(by_item.values().all(|count| *count == PRESETS.len()));
        assert_eq!(plan.probes[0].shape, "schemas");
        assert!(estimated_neurons(14_000) > 86 && estimated_neurons(14_000) < 160);
        let tiny = cf_probe_plan(&results, 10, &[]);
        assert!(tiny.probes.is_empty());
        assert_eq!(tiny.estimated_neurons, 0);
    }

    #[test]
    fn manifest_and_results_json_are_schema_versioned() {
        let results = run_audit(DEFAULT_SEED, 1);
        let manifest = corpus_manifest(&results);
        assert_eq!(manifest.schema_version, 1);
        assert_eq!(manifest.items.len(), SHAPES.len());
        assert!(manifest.source.contains("no production prompts"));
        let exported = results_json(&results);
        assert_eq!(exported.schema_version, 1);
        assert_eq!(exported.overall.len(), PRESETS.len());
        assert_eq!(exported.per_shape.len(), SHAPES.len() * PRESETS.len());
        let strong = exported.overall.iter().find(|row| row.preset == "Strong").unwrap();
        assert_eq!(strong.profile.as_deref(), Some("aggressive"));
        assert!(serde_json::to_string(&exported).unwrap().contains("wilson_low"));
        assert!(serde_json::to_string(&manifest).unwrap().contains("tool-logs-00"));
    }

    #[test]
    fn cf_results_parse_and_render() {
        let text = r#"{
            "model": "@cf/zai-org/glm-4.7-flash",
            "max_neurons": 1500,
            "spent_neurons": 321.0,
            "complete": true,
            "results": [{
                "probe_id": "adversarial-00:strong",
                "item_id": "adversarial-00",
                "shape": "adversarial",
                "preset": "Strong",
                "neurons": 321.0,
                "expect_hits": 4,
                "expect_total": 7,
                "answer": "tersely"
            }]
        }"#;
        let parsed = parse_cf_results(text).unwrap();
        assert_eq!(parsed.results.len(), 1);
        let results = run_audit(DEFAULT_SEED, 1);
        let report = render_report(&results, Some(&parsed));
        assert!(report.contains("actual spend 321 neurons"));
        assert!(report.contains("adversarial-00:strong"));
    }
}
