//! Fixtures for [`super::schema_guard`] — mirrors
//! `tests/unit/schema-coercion.test.ts` and its contains-count companion at
//! upstream EDGE `e5853e43`.
//!
//! Kept in a separate file (upstream runs its own test suite) so the
//! implementation reads as the port it is. Registered `#[cfg(test)]` only in
//! `src/translate/mod.rs`.

use super::schema_guard::{
    coerce_schema_numeric_fields, coerce_tool_schemas,
    normalize_claude_request_tool_schemas_in_place, normalize_claude_tool_input_schema,
    normalize_request_tool_schemas, sanitize_tool_description,
};
use serde_json::{json, Value};

/// `coerceSchemaNumericFields converts string numbers to actual numbers`.
#[test]
fn numeric_strings_become_numbers() {
    let schema = json!({
        "type": "object",
        "properties": { "items": { "type": "array", "minItems": "1", "maxItems": "2" } },
        "minimum": "5"
    });
    let result = coerce_schema_numeric_fields(&schema);
    assert_eq!(result["minimum"], json!(5));
    assert_eq!(result["properties"]["items"]["minItems"], json!(1));
    assert_eq!(result["properties"]["items"]["maxItems"], json!(2));
}

/// `coerceSchemaNumericFields ignores non-numeric strings`.
#[test]
fn non_numeric_strings_are_left_alone() {
    let schema = json!({"minimum": "abc", "maximum": "10.5"});
    let result = coerce_schema_numeric_fields(&schema);
    assert_eq!(result["minimum"], json!("abc"));
    assert_eq!(result["maximum"], json!(10.5));
}

/// Hex and exponent-in-a-bad-place are *not* JS `Number()` inputs worth
/// honouring: a schema keyword carrying `0x10` is caller data, not a count.
#[test]
fn non_decimal_numeric_strings_are_left_alone() {
    let schema = json!({"minLength": "0x10", "maxLength": "  ", "multipleOf": "+2.5"});
    let result = coerce_schema_numeric_fields(&schema);
    assert_eq!(result["minLength"], json!("0x10"));
    assert_eq!(result["maxLength"], json!("  "));
    assert_eq!(result["multipleOf"], json!(2.5));
}

/// Size limits beyond `Number.MAX_SAFE_INTEGER` keep their original string.
#[test]
fn oversized_size_limits_keep_the_string() {
    let schema = json!({"maxItems": "9007199254740992"});
    let result = coerce_schema_numeric_fields(&schema);
    assert_eq!(result["maxItems"], json!("9007199254740992"));
}

/// `translated Codex tools coerce contains counts and strip defaults`.
#[test]
fn contains_counts_coerce_and_defaults_are_stripped() {
    let parameters = json!({
        "type": "object",
        "properties": {
            "groups": {
                "type": "array",
                "contains": {
                    "type": "array",
                    "contains": {"type": "integer"},
                    "minContains": " 0 ",
                    "maxContains": "3"
                },
                "minContains": "1",
                "maxContains": "2"
            },
            "limit": {"type": "integer", "default": "1"}
        }
    });
    let tools = coerce_tool_schemas(&json!([{
        "type": "function",
        "name": "list_resources",
        "parameters": parameters
    }]));
    let properties = &tools[0]["parameters"]["properties"];
    assert_eq!(
        *properties,
        json!({
            "groups": {
                "type": "array",
                "contains": {
                    "type": "array",
                    "contains": {"type": "integer"},
                    "minContains": 0,
                    "maxContains": 3
                },
                "minContains": 1,
                "maxContains": 2
            },
            "limit": {"type": "integer"}
        })
    );
}

/// `contains counts only coerce non-negative safe integer strings`.
#[test]
fn contains_counts_reject_everything_but_plain_non_negative_integers() {
    for value in [
        json!("-1"),
        json!("1.5"),
        json!("1.00000000000000001"),
        json!("9007199254740992"),
        json!(""),
        json!("NaN"),
        json!(0),
        json!(2),
    ] {
        let schema = json!({"type": "array", "contains": true, "minContains": value.clone(), "maxContains": value});
        assert_eq!(
            coerce_schema_numeric_fields(&schema),
            schema,
            "value {value} must pass through unchanged"
        );
    }

    let schema = json!({"maxContains": "9007199254740991"});
    assert_eq!(
        coerce_schema_numeric_fields(&schema),
        json!({"maxContains": 9007199254740991i64})
    );
}

/// `coerceToolSchemas applies coercion to OpenAI tools`.
#[test]
fn chat_completions_tools_are_coerced() {
    let tools = json!([{
        "type": "function",
        "function": {"name": "test", "parameters": {"properties": {"val": {"minLength": "2"}}}}
    }]);
    let result = coerce_tool_schemas(&tools);
    assert_eq!(
        result[0]["function"]["parameters"]["properties"]["val"]["minLength"],
        json!(2)
    );
}

/// `coerceToolSchemas applies coercion to Claude tools`.
#[test]
fn claude_tools_are_coerced() {
    let tools = json!([{
        "name": "test",
        "input_schema": {"properties": {"val": {"maxLength": "10"}}}
    }]);
    let result = coerce_tool_schemas(&tools);
    assert_eq!(
        result[0]["input_schema"]["properties"]["val"]["maxLength"],
        json!(10)
    );
}

/// Gemini declarations carry `parameters` one level deeper.
#[test]
fn gemini_function_declarations_are_coerced() {
    let tools = json!([{
        "functionDeclarations": [
            {"name": "test", "parameters": {"properties": {"val": {"minItems": "3"}}}}
        ]
    }]);
    let result = coerce_tool_schemas(&tools);
    assert_eq!(
        result[0]["functionDeclarations"][0]["parameters"]["properties"]["val"]["minItems"],
        json!(3)
    );
}

/// Lookaround patterns are dropped; a plain pattern survives.
#[test]
fn lookaround_patterns_are_dropped() {
    for pattern in ["^(?=.*@).+$", "(?!x)y", "a(?<=b)c", "a(?<!b)c"] {
        let schema = json!({"type": "string", "pattern": pattern});
        assert_eq!(
            coerce_schema_numeric_fields(&schema),
            json!({"type": "string"}),
            "{pattern} should be dropped"
        );
    }
    let kept = json!({"type": "string", "pattern": "^[a-z]+$"});
    assert_eq!(coerce_schema_numeric_fields(&kept), kept);
}

/// Unicode property escapes are dropped unless the backslash is escaped.
#[test]
fn unicode_property_escapes_are_dropped_only_when_unescaped() {
    let dropped = json!({"type": "string", "pattern": "^\\p{Cc}$"});
    assert_eq!(
        coerce_schema_numeric_fields(&dropped),
        json!({"type": "string"})
    );

    let kept = json!({"type": "string", "pattern": "^\\\\p{Cc}$"});
    assert_eq!(coerce_schema_numeric_fields(&kept), kept);
}

/// `keepOpaqueObjectSchemasOpen`.
#[test]
fn opaque_object_schemas_are_opened() {
    assert_eq!(
        coerce_schema_numeric_fields(&json!({"type": "object"})),
        json!({"type": "object", "properties": {}, "additionalProperties": true})
    );
    assert_eq!(
        coerce_schema_numeric_fields(&json!({"properties": {}})),
        json!({"properties": {}, "additionalProperties": true})
    );
    // An explicit policy is never overridden.
    let closed = json!({"type": "object", "additionalProperties": false});
    assert_eq!(coerce_schema_numeric_fields(&closed), closed);
}

/// `default` is stripped at every depth.
#[test]
fn defaults_are_stripped_recursively() {
    let schema = json!({
        "type": "object",
        "properties": {
            "a": {"type": "string", "default": "x"},
            "b": {"type": "array", "items": {"type": "integer", "default": 0}}
        },
        "default": {"b": 1}
    });
    assert_eq!(
        coerce_schema_numeric_fields(&schema),
        json!({
            "type": "object",
            "properties": {
                "a": {"type": "string"},
                "b": {"type": "array", "items": {"type": "integer"}}
            }
        })
    );
}

/// Multi-branch unions keep every branch (never collapsed to one).
#[test]
fn multi_branch_unions_are_preserved() {
    let schema = json!({"anyOf": [{"type": "string"}, {"type": "null"}]});
    assert_eq!(coerce_schema_numeric_fields(&schema), schema);
}

/// `required` names are caller data and are never repaired.
#[test]
fn required_names_are_not_repaired() {
    let schema = json!({
        "type": "object",
        "properties": {"known": {"type": "string"}},
        "required": ["known", "missing"]
    });
    assert_eq!(
        coerce_schema_numeric_fields(&schema),
        json!({
            "type": "object",
            "properties": {"known": {"type": "string"}},
            "required": ["known", "missing"]
        })
    );
}

/// `sanitizeToolDescription converts null to empty string (OpenAI format)`.
#[test]
fn null_description_becomes_empty_string() {
    let tool = json!({"type": "function", "function": {"name": "test", "description": null, "parameters": {}}});
    assert_eq!(
        sanitize_tool_description(&tool)["function"]["description"],
        json!("")
    );
}

/// `sanitizeToolDescription converts number to string (OpenAI format)`.
#[test]
fn numeric_description_becomes_string() {
    let tool = json!({"type": "function", "function": {"name": "test", "description": 42}});
    assert_eq!(
        sanitize_tool_description(&tool)["function"]["description"],
        json!("42")
    );
}

/// `sanitizeToolDescription handles Claude format` + preserves valid strings.
#[test]
fn claude_description_is_normalized_and_strings_survive() {
    let null_tool = json!({"name": "test", "description": null, "input_schema": {}});
    assert_eq!(
        sanitize_tool_description(&null_tool)["description"],
        json!("")
    );

    let kept = json!({"name": "test", "description": "A useful tool", "input_schema": {}});
    assert_eq!(
        sanitize_tool_description(&kept)["description"],
        json!("A useful tool")
    );
}

/// The whole-body pass is a no-op when there are no tools.
#[test]
fn bodies_without_tools_are_returned_untouched() {
    let body = json!({"model": "x", "messages": [{"role": "user", "content": "hi"}]});
    assert_eq!(normalize_request_tool_schemas(&body), body);

    let weird = json!({"tools": "not-an-array"});
    assert_eq!(normalize_request_tool_schemas(&weird), weird);
}

/// The whole-body pass chains coercion and description cleanup in the upstream
/// order.
#[test]
fn whole_body_pass_chains_both_steps() {
    let body: Value = json!({
        "model": "x",
        "tools": [{
            "type": "function",
            "function": {
                "name": "f",
                "description": null,
                "parameters": {"properties": {"n": {"type": "integer", "minimum": "3"}}}
            }
        }]
    });
    let out = normalize_request_tool_schemas(&body);
    assert_eq!(out["tools"][0]["function"]["description"], json!(""));
    assert_eq!(
        out["tools"][0]["function"]["parameters"]["properties"]["n"]["minimum"],
        json!(3)
    );
    // Sibling keys outside `tools` survive verbatim.
    assert_eq!(out["model"], json!("x"));
}

/// `normalizeClaudeToolInputSchema flattens a root anyOf` — Anthropic rejects
/// `input_schema does not support oneOf, allOf, or anyOf at the top level`.
#[test]
fn claude_root_any_of_is_flattened() {
    let schema = json!({
        "anyOf": [
            {"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]},
            {"type": "object", "properties": {"b": {"type": "integer"}}, "required": ["b"]}
        ]
    });
    let out = normalize_claude_tool_input_schema(&schema);
    assert!(out.get("anyOf").is_none());
    assert_eq!(out["type"], json!("object"));
    assert_eq!(out["properties"]["a"], json!({"type": "string"}));
    assert_eq!(out["properties"]["b"], json!({"type": "integer"}));
    // anyOf branch requirements are alternatives — promoting them would reject
    // calls the original schema accepts.
    assert!(out.get("required").is_none());
}

/// Only `allOf` contributes `required`, and a caller-declared root `required`
/// survives the merge.
#[test]
fn claude_all_of_merges_required_first_occurrence_wins() {
    let schema = json!({
        "allOf": [
            {"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a", "b"]},
            {"type": "object", "properties": {"a": {"type": "integer"}, "c": {}}, "required": ["b", "c"]}
        ],
        "required": ["a"]
    });
    let out = normalize_claude_tool_input_schema(&schema);
    assert_eq!(out["required"], json!(["a", "b", "c"]));
    // First branch wins a name collision.
    assert_eq!(out["properties"]["a"], json!({"type": "string"}));
    assert_eq!(out["properties"]["c"], json!({}));
}

/// Non-object branches cannot contribute properties; a nested union is left
/// alone, and a union-free schema is returned untouched.
#[test]
fn claude_flatten_skips_non_object_branches_and_nested_unions() {
    let schema = json!({
        "oneOf": [
            {"type": "string"},
            {"allOf": [{"type": "object", "properties": {"a": {}}}]}
        ]
    });
    let out = normalize_claude_tool_input_schema(&schema);
    assert!(out.get("oneOf").is_none());
    // The allOf branch is nested inside a branch, which has no type, so it
    // contributes its own `properties` map only — it is not flattened further.
    assert_eq!(out["type"], json!("object"));
    assert_eq!(out["properties"], json!({}));

    let plain = json!({"type": "object", "properties": {"x": {}}});
    assert_eq!(normalize_claude_tool_input_schema(&plain), plain);
}

/// The wire-in only rewrites Claude bodies; a body without tools is a no-op.
#[test]
fn claude_wire_in_is_scoped_to_tools() {
    let mut body = json!({
        "tools": [{
            "name": "f",
            "input_schema": {
                "anyOf": [{"type": "object", "properties": {"a": {"type": "string"}}}]
            }
        }, {"name": "g", "input_schema": {"type": "object"}}]
    });
    assert!(normalize_claude_request_tool_schemas_in_place(&mut body));
    assert_eq!(body["tools"][0]["input_schema"]["type"], json!("object"));
    assert_eq!(
        body["tools"][0]["input_schema"]["properties"]["a"],
        json!({"type": "string"})
    );
    // A union-free schema is byte-identical.
    assert_eq!(body["tools"][1]["input_schema"], json!({"type": "object"}));

    let mut empty = json!({"model": "m", "messages": []});
    assert!(!normalize_claude_request_tool_schemas_in_place(&mut empty));
}
