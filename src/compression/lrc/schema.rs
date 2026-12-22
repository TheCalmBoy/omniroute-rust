//! LRC tools-schema compaction.
//!
//! The schema is the only part of an agent request that is *byte-identical on
//! every single turn*, so it is pure overhead: the median real request carries
//! ~21.5k tokens of tool definitions (up to 40k with MCP servers attached).
//!
//! Three deterministic modes:
//! - `spec`: strip noise keys, drop nested property descriptions, truncate
//!   top-level descriptions. Parameter names / required sets never change.
//! - `stub`: additionally flatten each parameter object to `{"type": ...}` and
//!   keep a one-line description (names + required still exact).
//! - `prune`: additionally drop tools whose namespace was never used in this
//!   conversation (opt-in: the model then cannot call them at all).

use crate::compression::lrc::gates::estimate_tokens_mixed;
use serde_json::{json, Map, Value};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaMode {
    Off,
    Spec,
    Stub,
    Prune,
}

impl SchemaMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Some(Self::Off),
            "spec" | "lite" => Some(Self::Spec),
            "stub" => Some(Self::Stub),
            "prune" | "aggressive" => Some(Self::Prune),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Spec => "spec",
            Self::Stub => "stub",
            Self::Prune => "prune",
        }
    }
}

/// Keys with no callable semantics. `additionalProperties` is NOT noise:
/// strict-mode tools require `additionalProperties: false` and upstreams
/// reject the schema without it. `default`, `examples`, `deprecated` and
/// `$id` (which `$ref` resolution depends on) are likewise semantic.
const NOISE_KEYS: &[&str] = &["$schema", "$comment", "title"];

/// OpenAI: `{type:"function", function:{...}}`; Anthropic: `{name, description, input_schema}`.
fn tool_core(tool: &Value) -> Option<&Value> {
    if let Some(f) = tool.get("function") {
        return Some(f);
    }
    if tool.get("name").is_some() {
        return Some(tool);
    }
    None
}

fn tool_name(tool: &Value) -> String {
    tool_core(tool)
        .and_then(|f| f.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn param_key(tool: &Value) -> &'static str {
    let core = match tool_core(tool) {
        Some(c) => c,
        None => return "parameters",
    };
    if core.get("parameters").is_some() {
        "parameters"
    } else if core.get("input_schema").is_some() {
        "input_schema"
    } else {
        "parameters"
    }
}

/// Shape fingerprint that compression must preserve exactly.
fn fingerprint(tool: &Value) -> (String, Vec<String>, Vec<String>) {
    let core = match tool_core(tool) {
        Some(c) => c,
        None => return (String::new(), Vec::new(), Vec::new()),
    };
    let name = core.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let key = param_key(tool);
    let schema = core.get(key);
    let mut props: Vec<String> = schema
        .and_then(|s| s.get("properties"))
        .and_then(|p| p.as_object())
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    props.sort();
    let mut required: Vec<String> = schema
        .and_then(|s| s.get("required"))
        .and_then(|r| r.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    required.sort();
    (name, props, required)
}

/// A description carrying a prohibition or a secret-handling rule is an
/// instruction, not filler: truncating or dropping it can delete the
/// warning half ("NEVER read credentials…") and keep the invitation.
fn description_is_safety_critical(d: &str) -> bool {
    let lower = d.to_ascii_lowercase();
    [
        "never", "must not", "do not", "don't", "forbidden", "prohibited",
        "secret", "credential", "password", "private key", "api key",
        "token", "only use", "do not use", "not allowed",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn truncate_description(v: &mut Value) {
    if let Some(obj) = v.as_object_mut() {
        let mut replace: Option<String> = None;
        if let Some(d) = obj.get("description").and_then(|d| d.as_str()) {
            if d.chars().count() > 240 && !description_is_safety_critical(d) {
                let mut cut: String = d.chars().take(240).collect();
                // Prefer a sentence boundary so the kept text is whole
                // sentences, never a warning cut in half.
                if let Some(idx) = cut.rfind(". ") {
                    if idx >= 80 {
                        cut.truncate(idx + 1);
                        replace = Some(cut.clone());
                    }
                }
                if replace.is_none() {
                    if let Some(idx) = cut.rfind(' ') {
                        cut.truncate(idx);
                    }
                    cut.push('…');
                    replace = Some(cut);
                }
            }
        }
        if let Some(cut) = replace {
            obj.insert("description".to_string(), Value::String(cut));
        }
    }
}

/// Depth-limited rewrite: noise keys removed everywhere, nested descriptions
/// dropped below the schema root, `stub` flattens property schemas.
fn rewrite_schema(
    node: &Value,
    mode: SchemaMode,
    depth: usize,
    is_root: bool,
    keys_are_names: bool,
) -> Value {
    match node {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                // Inside `properties`/`$defs`/etc. the keys are parameter
                // names, not schema keywords: a parameter literally named
                // `title` or `description` must never be dropped as noise
                // (the top-level fingerprint caught that, nested schemas
                // silently lost the parameter).
                if !keys_are_names && NOISE_KEYS.contains(&k.as_str()) {
                    continue;
                }
                // Spec mode keeps descriptions (they are how the model
                // knows what a parameter means); only Stub/Prune drop
                // nested ones.
                if mode != SchemaMode::Spec
                    && !keys_are_names
                    && k == "description"
                    && depth >= 2
                    && !v.as_str().is_some_and(description_is_safety_critical)
                {
                    continue;
                }
                if mode == SchemaMode::Stub && depth >= 3 && !keys_are_names {
                    // Property bodies collapse, but composition/reference
                    // keywords stay: dropping `anyOf`/`$ref`/`items` left
                    // `{}` schemas with no type information at all. A
                    // safety-critical description stays too: dropping it
                    // here deleted the warning before rewrite_tool's
                    // stub flattening could preserve it.
                    if !(k == "description"
                        && v.as_str().is_some_and(description_is_safety_critical))
                        && !matches!(
                            k.as_str(),
                            "type"
                                | "enum"
                                | "const"
                                | "required"
                                | "anyOf"
                                | "oneOf"
                                | "allOf"
                                | "not"
                                | "$ref"
                                | "items"
                                | "properties"
                                | "format"
                                | "pattern"
                        )
                    {
                        continue;
                    }
                }
                let child_keys_are_names = matches!(
                    k.as_str(),
                    "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas"
                );
                out.insert(
                    k.clone(),
                    rewrite_schema(v, mode, depth + 1, false, child_keys_are_names),
                );
            }
            if is_root && mode != SchemaMode::Stub && mode != SchemaMode::Spec {
                // root descriptions are kept but truncated
                let mut val = Value::Object(out);
                truncate_description(&mut val);
                return val;
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| rewrite_schema(v, mode, depth, false, false))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn rewrite_tool(tool: &Value, mode: SchemaMode) -> Value {
    let mut out = tool.clone();
    if let Some(core) = out.get("function").cloned() {
        let mut new_core = rewrite_schema(&core, mode, 0, true, false);
        // stub: properties collapse to `{"type": ...}`
        if mode == SchemaMode::Stub {
            let key = if core.get("parameters").is_some() { "parameters" } else { "input_schema" };
            if let Some(schema) = new_core.get_mut(key).and_then(|s| s.as_object_mut()) {
                if let Some(props) = schema.get_mut("properties").and_then(|p| p.as_object_mut()) {
                    for (_, pv) in props.iter_mut() {
                        if let Some(ty) = pv.get("type").cloned() {
                            let safety = pv
                                .get("description")
                                .and_then(|d| d.as_str())
                                .filter(|d| description_is_safety_critical(d))
                                .map(str::to_string);
                            *pv = match safety {
                                Some(d) => json!({"type": ty, "description": d}),
                                None => json!({"type": ty}),
                            };
                        }
                    }
                }
            }
        }
        out["function"] = new_core;
        return out;
    }
    // Anthropic-shaped tool
    let mut new_tool = rewrite_schema(tool, mode, 0, true, false);
    if mode == SchemaMode::Stub {
        let key = if tool.get("input_schema").is_some() { "input_schema" } else { "parameters" };
        if let Some(schema) = new_tool.get_mut(key).and_then(|s| s.as_object_mut()) {
            if let Some(props) = schema.get_mut("properties").and_then(|p| p.as_object_mut()) {
                for (_, pv) in props.iter_mut() {
                    if let Some(ty) = pv.get("type").cloned() {
                        let safety = pv
                            .get("description")
                            .and_then(|d| d.as_str())
                            .filter(|d| description_is_safety_critical(d))
                            .map(str::to_string);
                        *pv = match safety {
                            Some(d) => json!({"type": ty, "description": d}),
                            None => json!({"type": ty}),
                        };
                    }
                }
            }
        }
    }
    new_tool
}

fn namespace_of(name: &str) -> &str {
    if let Some(rest) = name.strip_prefix("mcp__") {
        if let Some(idx) = rest.find("__") {
            return &name[..5 + idx];
        }
    }
    ""
}

/// Compact a `tools` array. Returns the new array, the applied technique names
/// and (original_tokens, compacted_tokens).
pub fn compact_tools(tools: &Value, mode: SchemaMode, used_tools: &HashSet<String>) -> (Value, Vec<String>, (i64, i64)) {
    let empty: Vec<Value> = Vec::new();
    let arr = tools.as_array().unwrap_or(&empty);
    if arr.is_empty() || mode == SchemaMode::Off {
        return (tools.clone(), Vec::new(), (0, 0));
    }
    let original_tokens = estimate_tokens_mixed(&serde_json::to_string(tools).unwrap_or_default());
    let mut techniques: Vec<String> = Vec::new();
    let mut out: Vec<Value> = Vec::new();

    let used_namespaces: HashSet<String> = used_tools
        .iter()
        .map(|n| namespace_of(n).to_string())
        .filter(|n| !n.is_empty())
        .collect();

    for tool in arr {
        let name = tool_name(tool);
        if mode == SchemaMode::Prune && !name.is_empty() {
            let ns = namespace_of(&name);
            if !ns.is_empty() && !used_namespaces.contains(ns) {
                techniques.push("lrc-schema-prune".to_string());
                continue;
            }
        }
        let before_fp = fingerprint(tool);
        let compacted = rewrite_tool(tool, mode);
        let after_fp = fingerprint(&compacted);
        if before_fp != after_fp {
            // Never ship a schema whose callable shape changed.
            techniques.push("lrc-schema-reverted".to_string());
            out.push(tool.clone());
            continue;
        }
        if compacted != *tool {
            techniques.push("lrc-schema".to_string());
        }
        out.push(compacted);
    }

    // Pruning every tool while the request still carries `tools` (and
    // possibly a forced `tool_choice`) produces an empty array some
    // upstreams reject outright; keep the original set instead.
    if out.is_empty() && !arr.is_empty() {
        return (tools.clone(), Vec::new(), (original_tokens, original_tokens));
    }
    let value = Value::Array(out);
    let compacted_tokens = estimate_tokens_mixed(&serde_json::to_string(&value).unwrap_or_default());
    (value, techniques, (original_tokens, compacted_tokens))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn openai_tools() -> Value {
        json!([
            {"type": "function", "function": {
                "name": "read",
                "description": "Read a file from disk. ".to_string() + &"x".repeat(400),
                "parameters": {"type": "object", "title": "read_args",
                    "additionalProperties": false,
                    "properties": {
                        "file_path": {"type": "string", "title": "File Path",
                                      "description": "Absolute path of the file to read"},
                        "limit": {"type": "integer", "default": 2000, "description": "max lines"}
                    },
                    "required": ["file_path"]}}},
            {"type": "function", "function": {
                "name": "mcp__docs__search",
                "description": "Search documents",
                "parameters": {"type": "object", "properties": {"q": {"type": "string"}},"required": ["q"]}}}
        ])
    }

    #[test]
    fn spec_mode_preserves_callable_shape() {
        let tools = openai_tools();
        let used: HashSet<String> = ["read".to_string()].into_iter().collect();
        let (out, tech, (before, after)) = compact_tools(&tools, SchemaMode::Spec, &used);
        let arr = out.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        for (orig, new) in tools.as_array().unwrap().iter().zip(arr.iter()) {
            assert_eq!(fingerprint(orig), fingerprint(new), "shape must not change");
        }
        assert!(after < before, "expected savings: {before} -> {after}");
        assert!(tech.contains(&"lrc-schema".to_string()));
        // noise keys are gone
        let s = serde_json::to_string(&out).unwrap();
        assert!(s.contains("additionalProperties"), "semantic key kept: {s}");
        assert!(!s.contains("\"title\""));
    }

    #[test]
    fn prune_drops_unused_namespaces() {
        let tools = openai_tools();
        let used: HashSet<String> = ["read".to_string()].into_iter().collect();
        let (out, tech, _) = compact_tools(&tools, SchemaMode::Prune, &used);
        let arr = out.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(tool_name(&arr[0]), "read");
        assert!(tech.contains(&"lrc-schema-prune".to_string()));
    }

    #[test]
    fn stub_keeps_names_and_required() {
        let tools = openai_tools();
        let used: HashSet<String> = HashSet::new();
        let (out, _, _) = compact_tools(&tools, SchemaMode::Stub, &used);
        for (orig, new) in tools.as_array().unwrap().iter().zip(out.as_array().unwrap().iter()) {
            assert_eq!(fingerprint(orig), fingerprint(new));
        }
    }

    #[test]
    fn strict_schema_and_semantic_keys_survive() {
        let tools = json!([{"type":"function","function":{"name":"f","strict":true,
            "parameters":{"type":"object","additionalProperties":false,
                "properties":{"title":{"type":"string","default":"x"},
                              "cfg":{"type":"object","additionalProperties":false,
                                     "properties":{"description":{"type":"string"}}}},
                "required":["title"]}}}]);
        let (out, _, _) = compact_tools(&tools, SchemaMode::Spec, &HashSet::new());
        let text = serde_json::to_string(&out).unwrap();
        assert!(text.contains("additionalProperties"), "{text}");
        assert!(text.contains("\"title\":{\"type\":\"string\",\"default\":\"x\"}"), "{text}");
        assert!(text.contains("\"description\":{\"type\":\"string\"}"), "{text}");
    }

    #[test]
    fn prune_never_empties_the_tool_set() {
        let tools = json!([{"type":"function","function":{"name":"mcp__docs__search",
            "parameters":{"type":"object","properties":{"q":{"type":"string"}},"required":["q"]}}}]);
        let (out, _, _) = compact_tools(&tools, SchemaMode::Prune, &HashSet::new());
        assert_eq!(out.as_array().unwrap().len(), 1);
    }

    #[test]
    fn r27c_safety_descriptions_are_never_truncated_or_dropped() {
        let long = format!(
            "Read a file from disk. {} NEVER use this tool for files under /secrets; never read credentials, private keys, or tokens; use the vault tool instead.",
            "Useful for inspecting source code and configuration. ".repeat(6)
        );
        let tools = json!([{"type":"function","function":{"name":"read_file",
            "description": long,
            "parameters":{"type":"object","properties":{
                "path":{"type":"string","description":"NEVER pass a /secrets path or a credential file"},
                "limit":{"type":"integer","description":"max lines to return"}},
                "required":["path"]}}}]);
        for mode in [SchemaMode::Stub, SchemaMode::Prune] {
            let (out, _, _) = compact_tools(&tools, mode, &HashSet::new());
            let text = serde_json::to_string(&out).unwrap();
            assert!(text.contains("use the vault tool instead"), "{mode:?}: {text}");
            assert!(text.contains("NEVER pass a /secrets path"), "{mode:?}: {text}");
        }
    }

    #[test]
    fn off_mode_is_noop() {
        let tools = openai_tools();
        let used = HashSet::new();
        let (out, tech, stats) = compact_tools(&tools, SchemaMode::Off, &used);
        assert_eq!(out, tools);
        assert!(tech.is_empty());
        assert_eq!(stats, (0, 0));
    }
}
