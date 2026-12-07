//! DeepSeek web-tool request binding (request-side subset of the upstream translator).
//!
//! The caller's OpenAI `tools` array is the catalogue. This module adds a per-request
//! nonce to each function schema and a compact system instruction to bind model output
//! to those tools. It does not implement the upstream response parser.

use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn new_nonce() -> String {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let counter = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{:08x}{:04x}", time as u32, counter as u16)
}

/// Bind the caller-provided function catalogue for a DeepSeek web-tool request.
///
/// Returns false and leaves `body` untouched when disabled, not a DeepSeek model,
/// no tools were requested, or an existing system message already carries a tool
/// contract. Existing contracts are preserved rather than merged.
pub fn bind_deepseek_web_tools(body: &mut Value, model: &str, enabled: bool) -> bool {
    bind_with_nonce(body, model, enabled, &new_nonce())
}

fn bind_with_nonce(body: &mut Value, model: &str, enabled: bool, nonce: &str) -> bool {
    if !enabled || !model.to_ascii_lowercase().contains("deepseek") {
        return false;
    }
    let messages = body.get("messages").and_then(Value::as_array);
    if messages.is_none() {
        return false;
    }
    if messages.is_some_and(|messages| {
        messages.iter().any(|message| {
            message.get("role").and_then(Value::as_str) == Some("system")
                && message
                    .get("content")
                    .and_then(Value::as_str)
                    .is_some_and(|content| content.contains("You can call tools. To call a tool"))
        })
    }) {
        return false;
    }
    let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) else {
        return false;
    };
    if tools.is_empty() {
        return false;
    }

    for tool in tools.iter_mut() {
        let Some(function) = tool.get_mut("function").and_then(Value::as_object_mut) else {
            continue;
        };
        if function.get("name").and_then(Value::as_str).is_none() {
            continue;
        }
        let Some(schema) = function
            .get_mut("parameters")
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        let properties = schema.entry("properties").or_insert_with(|| json!({}));
        let Some(properties) = properties.as_object_mut() else {
            continue;
        };
        properties.insert("_nonce".into(), json!({"type":"string", "const":nonce}));
        let required = schema.entry("required").or_insert_with(|| json!([]));
        if let Some(required) = required.as_array_mut() {
            if !required
                .iter()
                .any(|field| field.as_str() == Some("_nonce"))
            {
                required.push(json!("_nonce"));
            }
        }
    }

    let tool_lines = body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| {
            let function = tool.get("function")?;
            let name = function.get("name")?.as_str()?;
            let description = function
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            let schema = function
                .get("parameters")
                .map(Value::to_string)
                .unwrap_or_default();
            Some(if description.is_empty() {
                format!("- {name}\n  parameters: {schema}")
            } else {
                format!("- {name}: {description}\n  parameters: {schema}")
            })
        })
        .collect::<Vec<_>>();
    if tool_lines.is_empty() {
        return false;
    }
    let prompt = format!(
        "You can call tools. To call a tool, output ONLY this exact block (no markdown fence):\n<tool>{{\"name\": \"<tool_name>\", \"arguments\": {{ ... }}, \"_nonce\": \"{nonce}\"}}</tool>\nRules:\n- Use exactly <tool>...</tool>; do not use alternate wrappers.\n- Include the secret binding \"_nonce\": \"{nonce}\" exactly as shown.\n- The name must be one of the tools below and arguments must be a JSON object.\n- When no tool is needed, answer normally.\n\nAvailable tools:\n{}",
        tool_lines.join("\n")
    );
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return false;
    };
    if let Some(system) = messages
        .iter_mut()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("system"))
    {
        let content = system.get("content").and_then(Value::as_str).unwrap_or("");
        system["content"] = json!(format!("{prompt}\n\n{content}"));
    } else {
        messages.insert(0, json!({"role":"system", "content":prompt}));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::bind_with_nonce;
    use serde_json::{json, Value};

    fn request() -> Value {
        json!({
            "model": "deepseek-v4-flash",
            "messages": [{"role":"user", "content":"Search this"}],
            "tools": [{
                "type":"function",
                "function": {
                    "name":"web_search",
                    "description":"Search the web",
                    "parameters":{"type":"object", "properties":{"query":{"type":"string"}}, "required":["query"]}
                }
            }]
        })
    }

    #[test]
    fn non_deepseek_request_is_untouched() {
        let mut body = request();
        let before = body.clone();
        assert!(!bind_with_nonce(&mut body, "gpt-4.1", true, "testnonce"));
        assert_eq!(body, before);
    }

    #[test]
    fn deepseek_request_gets_the_nonce_bound_tool_contract() {
        let mut body = request();
        assert!(bind_with_nonce(
            &mut body,
            "deepseek-v4-flash",
            true,
            "testnonce"
        ));
        assert_eq!(
            body["tools"][0]["function"]["parameters"],
            json!({
                "type":"object",
                "properties":{
                    "query":{"type":"string"},
                    "_nonce":{"type":"string", "const":"testnonce"}
                },
                "required":["query", "_nonce"]
            })
        );
        assert_eq!(body["messages"][0]["role"], "system");
        // The rendered catalogue is JSON inside prose, so compare it by parsed
        // value: key order is serde_json's, not the contract's.
        let content = body["messages"][0]["content"].as_str().unwrap();
        let (header, rendered) = content
            .rsplit_once("  parameters: ")
            .expect("the catalogue line ends with the rendered schema");
        assert!(header.starts_with(
            "You can call tools. To call a tool, output ONLY this exact block (no markdown fence):\n"
        ));
        assert!(header.contains("- Use exactly <tool>...</tool>; do not use alternate wrappers."));
        assert!(header
            .contains("- Include the secret binding \"_nonce\": \"testnonce\" exactly as shown."));
        assert!(header.ends_with("- web_search: Search the web\n"));
        let rendered: Value = serde_json::from_str(rendered).expect("the schema is valid JSON");
        assert_eq!(
            rendered,
            json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "_nonce": {"type": "string", "const": "testnonce"}
                },
                "required": ["query", "_nonce"]
            })
        );
    }

    #[test]
    fn conflicting_existing_tool_block_is_preserved_without_merging() {
        let mut body = request();
        body["messages"][0] = json!({
            "role":"system",
            "content":"You can call tools. To call a tool, output ONLY this exact block (no markdown fence): conflicting contract"
        });
        let before = body.clone();
        assert!(!bind_with_nonce(
            &mut body,
            "deepseek-v4-flash",
            true,
            "testnonce"
        ));
        assert_eq!(body, before);
    }

    #[test]
    fn gateway_off_is_a_noop() {
        let mut body = request();
        let before = body.clone();
        assert!(!bind_with_nonce(
            &mut body,
            "deepseek-v4-flash",
            false,
            "testnonce"
        ));
        assert_eq!(body, before);
    }
}
