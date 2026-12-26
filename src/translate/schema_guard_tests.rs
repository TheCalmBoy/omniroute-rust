//! Fixtures for [`super::schema_guard`] — mirrors
//! `tests/unit/schema-coercion.test.ts` and its contains-count companion at
//! upstream EDGE `e5853e43`.
//!
//! Kept in a separate file (upstream runs its own test suite) so the
//! implementation reads as the port it is. Registered `#[cfg(test)]` only in
//! `src/translate/mod.rs`.

use super::schema_guard::{
    coerce_schema_numeric_fields_in_place, coerce_tool_schemas_in_place,
    inject_empty_reasoning_content_in_place, inject_omission_sentinel_in_place,
    inject_optional_enum_omission_for_tools_in_place,
    inject_optional_string_omission_for_tools_in_place,
    normalize_claude_request_tool_schemas_in_place,
    normalize_claude_tool_input_schema_in_place,
    normalize_request_for_wire_in_place, normalize_request_tool_schemas_in_place,
    sanitize_tool_description_in_place, sanitize_tool_id, should_inject_null_omission,
    should_inject_string_null_omission, widen_property_for_null_omission_in_place,
    widen_string_property_for_null_omission_in_place,
};
use serde_json::{json, Value};

// The production API is in-place only (the copying twins were deleted as
// dead weight); these test-local wrappers clone the fixture and run the
// in-place pass so the upstream fixtures keep their original shape.
fn coerce_schema_numeric_fields(schema: &Value) -> Value {
    let mut out = schema.clone();
    coerce_schema_numeric_fields_in_place(&mut out);
    out
}
fn coerce_tool_schemas(tools: &Value) -> Value {
    let mut out = tools.clone();
    coerce_tool_schemas_in_place(&mut out);
    out
}
fn sanitize_tool_description(tool: &Value) -> Value {
    let mut out = tool.clone();
    sanitize_tool_description_in_place(&mut out);
    out
}
fn sanitize_tool_descriptions(tools: &Value) -> Value {
    let mut out = tools.clone();
    if let Some(entries) = out.as_array_mut() {
        for entry in entries {
            sanitize_tool_description_in_place(entry);
        }
    }
    out
}
fn normalize_claude_tool_input_schema(schema: &Value) -> Value {
    let mut out = schema.clone();
    normalize_claude_tool_input_schema_in_place(&mut out);
    out
}
fn normalize_request_tool_schemas(body: &Value) -> Value {
    let mut out = body.clone();
    normalize_request_tool_schemas_in_place(&mut out);
    out
}
fn inject_optional_enum_omission_sentinel(schema: &Value) -> Value {
    let mut out = schema.clone();
    inject_omission_sentinel_in_place(
        &mut out,
        should_inject_null_omission,
        widen_property_for_null_omission_in_place,
    );
    out
}
fn inject_optional_string_omission_sentinel(schema: &Value) -> Value {
    let mut out = schema.clone();
    inject_omission_sentinel_in_place(
        &mut out,
        should_inject_string_null_omission,
        widen_string_property_for_null_omission_in_place,
    );
    out
}
fn inject_optional_enum_omission_for_tools(tools: &Value) -> Value {
    let mut out = tools.clone();
    inject_optional_enum_omission_for_tools_in_place(&mut out);
    out
}
fn inject_optional_string_omission_for_tools(tools: &Value) -> Value {
    let mut out = tools.clone();
    inject_optional_string_omission_for_tools_in_place(&mut out);
    out
}
fn inject_empty_reasoning_content_for_tool_calls(
    messages: &Value,
    provider: &str,
    model: &str,
) -> Value {
    let mut out = messages.clone();
    inject_empty_reasoning_content_in_place(&mut out, provider, model);
    out
}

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

/// `minProperties`/`maxProperties` are in `SIZE_LIMIT_FIELDS` and coerce
/// like their `minItems`/`maxItems` siblings, safe-integer guard included.
#[test]
fn property_count_limits_coerce_like_other_size_limits() {
    let schema = json!({
        "type": "object",
        "minProperties": "1",
        "maxProperties": "4",
        "properties": {
            "nested": {"type": "object", "minProperties": "0", "maxProperties": "2"}
        }
    });
    let result = coerce_schema_numeric_fields(&schema);
    assert_eq!(result["minProperties"], json!(1));
    assert_eq!(result["maxProperties"], json!(4));
    assert_eq!(result["properties"]["nested"]["minProperties"], json!(0));
    assert_eq!(result["properties"]["nested"]["maxProperties"], json!(2));

    for field in ["minProperties", "maxProperties"] {
        let oversized = json!({field: "9007199254740992"});
        assert_eq!(
            coerce_schema_numeric_fields(&oversized),
            oversized,
            "{field} beyond MAX_SAFE_INTEGER must keep its string"
        );
        let non_numeric = json!({field: "many"});
        assert_eq!(
            coerce_schema_numeric_fields(&non_numeric),
            non_numeric,
            "non-numeric {field} must pass through unchanged"
        );
        let already_numeric = json!({field: 3});
        assert_eq!(
            coerce_schema_numeric_fields(&already_numeric),
            already_numeric,
            "numeric {field} must pass through unchanged"
        );
    }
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

/// Wide `required` lists merge in first-occurrence order with duplicates
/// dropped — the dedup is a hash lookup now, not a rescan of everything
/// emitted so far (quadratic at this width before).
#[test]
fn claude_all_of_wide_required_merge_keeps_order_and_dedups() {
    let names = |range: std::ops::Range<usize>| -> Vec<Value> {
        range.map(|i| json!(format!("r{i}"))).collect()
    };
    let schema = json!({
        "allOf": [
            {"type": "object", "properties": {}, "required": names(0..20_000)},
            {"type": "object", "properties": {}, "required": names(10_000..30_000)}
        ],
        "required": ["root"]
    });
    let out = normalize_claude_tool_input_schema(&schema);
    let required = out["required"].as_array().unwrap();
    assert_eq!(required.len(), 30_001);
    assert_eq!(required[0], json!("root"));
    assert_eq!(required[1], json!("r0"));
    assert_eq!(required[20_000], json!("r19999"));
    assert_eq!(required[30_000], json!("r29999"));
}

/// A required name at the very end of a wide `required` list still blocks
/// omission widening, and optional siblings still widen — membership is
/// a set built once per schema, not a per-property rescan.
#[test]
fn omission_wide_required_membership_still_exact() {
    let mut properties = serde_json::Map::new();
    for i in 0..20_000 {
        properties.insert(format!("p{i}"), json!({"type": "string"}));
    }
    properties.insert("needed".into(), json!({"type": "string"}));
    let mut required: Vec<Value> = (0..20_000).map(|i| json!(format!("junk{i}"))).collect();
    required.push(json!("needed"));
    let schema = json!({
        "type": "object",
        "properties": Value::Object(properties),
        "required": required
    });
    let out = inject_optional_string_omission_sentinel(&schema);
    assert_eq!(out["properties"]["needed"], json!({"type": "string"}));
    assert_eq!(out["properties"]["p0"]["type"], json!(["string", "null"]));
    assert_eq!(
        out["properties"]["p19999"]["type"],
        json!(["string", "null"])
    );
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

/// In-place flatten: root properties win collisions, branch properties
/// move in, a non-object root `properties` is replaced, and a root
/// `required` with no string names survives when nothing merges into
/// it. A union-free schema reports no change and is left untouched.
#[test]
fn claude_flatten_in_place_preserves_root_wins_and_odd_shapes() {
    let mut schema = json!({
        "properties": {"a": {"type": "string"}},
        "allOf": [
            {"type": "object", "properties": {"a": {"type": "integer"}, "b": {}}, "required": ["b"]}
        ],
        "required": ["a", "b"]
    });
    assert!(normalize_claude_tool_input_schema_in_place(&mut schema));
    assert_eq!(
        schema,
        json!({
            "properties": {"a": {"type": "string"}, "b": {}},
            "required": ["a", "b"],
            "type": "object"
        })
    );

    let mut odd = json!({
        "oneOf": [{"type": "object", "properties": {"x": {}}}],
        "properties": "nope",
        "required": [3]
    });
    assert!(normalize_claude_tool_input_schema_in_place(&mut odd));
    assert_eq!(
        odd,
        json!({
            "properties": {"x": {}},
            "required": [3],
            "type": "object"
        })
    );

    let mut plain = json!({"type": "object", "properties": {"x": {}}});
    assert!(!normalize_claude_tool_input_schema_in_place(&mut plain));
    assert_eq!(plain, json!({"type": "object", "properties": {"x": {}}}));
}

/// Root flatten merges more than branch `properties`:
/// `patternProperties` and `dependentSchemas` are name-to-schema
/// maps like `properties` (root and earlier branches win), and
/// `dependentRequired` follows `required` — only `allOf`, whose
/// branches all apply, contributes it. Dropping them silently
/// widened the flattened schema past the branch constraints.
#[test]
fn claude_flatten_merges_pattern_and_dependent_maps() {
    let schema = json!({
        "patternProperties": {"^root_": {"type": "string"}},
        "dependentSchemas": {"a": {"required": ["root_dep"]}},
        "dependentRequired": {"a": ["root_req"]},
        "allOf": [
            {"type": "object",
             "properties": {"a": {"type": "string"}},
             "patternProperties": {"^root_": {"type": "integer"},
                                   "^x_": {"type": "boolean"}},
             "dependentSchemas": {"a": {"required": ["other"]},
                                  "b": {"required": ["c"]}},
             "dependentRequired": {"a": ["root_req", "b"], "b": ["c"]}},
            {"type": "object",
             "patternProperties": {"^x_": {"type": "null"}},
             "dependentRequired": {"a": ["d"]}}
        ]
    });
    let out = normalize_claude_tool_input_schema(&schema);
    assert!(out.get("allOf").is_none(), "{out}");
    assert_eq!(out["patternProperties"]["^root_"], json!({"type": "string"}), "{out}");
    assert_eq!(out["patternProperties"]["^x_"], json!({"type": "boolean"}), "{out}");
    assert_eq!(out["dependentSchemas"]["a"], json!({"required": ["root_dep"]}), "{out}");
    assert_eq!(out["dependentSchemas"]["b"], json!({"required": ["c"]}), "{out}");
    assert_eq!(out["dependentRequired"]["a"], json!(["root_req", "b", "d"]), "{out}");
    assert_eq!(out["dependentRequired"]["b"], json!(["c"]), "{out}");

    // anyOf branches contribute the schema maps (like
    // `properties`) but not `dependentRequired`: an alternative's
    // dependency must not reject calls the other branch accepts.
    let schema = json!({
        "anyOf": [
            {"type": "object",
             "patternProperties": {"^x_": {"type": "boolean"}},
             "dependentSchemas": {"b": {"required": ["c"]}},
             "dependentRequired": {"b": ["c"]}}
        ]
    });
    let out = normalize_claude_tool_input_schema(&schema);
    assert_eq!(out["patternProperties"]["^x_"], json!({"type": "boolean"}), "{out}");
    assert_eq!(out["dependentSchemas"]["b"], json!({"required": ["c"]}), "{out}");
    assert!(out.get("dependentRequired").is_none(), "{out}");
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

// ── Optional-field omission sentinels (#7023) ────────────────────────────
//
// Upstream `schemaCoercion.ts:449-520`, fixtures for
// `tests/unit/schema-coercion.test.ts` at EDGE `e5853e43`.

/// `enum_omission_sentinel_added_to_optional_enum_property` — an optional,
/// default-less enum property gains `null`, a nullable type and the note;
/// a required one and a defaulted one are untouched.
#[test]
fn enum_omission_sentinel_added_to_optional_enum_property() {
    let schema = json!({
        "type": "object",
        "properties": {
            "isolation": {"type": "string", "enum": ["local", "remote"], "description": "Where"},
            "mode": {"type": "string", "enum": ["a", "b"]},
            "level": {"type": "string", "enum": ["x"], "default": "x"}
        },
        "required": ["mode"]
    });
    let out = inject_optional_enum_omission_sentinel(&schema);
    assert_eq!(
        out["properties"]["isolation"]["enum"],
        json!(["local", "remote", null])
    );
    assert_eq!(
        out["properties"]["isolation"]["type"],
        json!(["string", "null"])
    );
    assert_eq!(
        out["properties"]["isolation"]["description"],
        json!("Where (null = omit this parameter)")
    );
    // Required ⇒ no sentinel.
    assert_eq!(out["properties"]["mode"], schema["properties"]["mode"]);
    // Declared default ⇒ no sentinel (the model can omit via the default).
    assert_eq!(out["properties"]["level"], schema["properties"]["level"]);

    // Idempotent: the note is never appended twice and `null` never repeats.
    let twice = inject_optional_enum_omission_sentinel(&out);
    assert_eq!(twice, out);
}

/// `enum_omission_for_tools_maps_each_tool_schema` — every flat Responses
/// tool's `parameters` is widened; a tool without parameters is untouched.
#[test]
fn enum_omission_for_tools_maps_each_tool_schema() {
    let tools = json!([
        {
            "type": "function",
            "name": "agent",
            "parameters": {
                "type": "object",
                "properties": {"isolation": {"type": "string", "enum": ["local", "remote"]}}
            }
        },
        {
            "type": "function",
            "name": "plain",
            "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}
        },
        {"type": "web_search"}
    ]);
    let out = inject_optional_enum_omission_for_tools(&tools);
    assert_eq!(
        out[0]["parameters"]["properties"]["isolation"]["enum"],
        json!(["local", "remote", null])
    );
    assert_eq!(out[1], tools[1]);
    assert_eq!(out[2], tools[2]);
}

/// `string_omission_sentinel_added_to_optional_string_property` — plain
/// strings widen the same way; a required string, a non-string, and an
/// already-nullable type stay byte-identical.
#[test]
fn string_omission_sentinel_added_to_optional_string_property() {
    let schema = json!({
        "type": "object",
        "properties": {
            "sessionID": {"type": "string"},
            "path": {"type": "string"},
            "count": {"type": "integer"},
            "already": {"type": ["string", "null"]}
        },
        "required": ["path"]
    });
    let out = inject_optional_string_omission_sentinel(&schema);
    assert_eq!(
        out["properties"]["sessionID"]["type"],
        json!(["string", "null"])
    );
    assert_eq!(
        out["properties"]["sessionID"]["description"],
        json!("null = omit this parameter")
    );
    assert_eq!(out["properties"]["path"], schema["properties"]["path"]);
    assert_eq!(out["properties"]["count"], schema["properties"]["count"]);
    assert_eq!(
        out["properties"]["already"],
        schema["properties"]["already"]
    );

    let twice = inject_optional_string_omission_sentinel(&out);
    assert_eq!(twice, out);
}

/// `string_omission_for_tools_maps_each_tool_schema` — both wire shapes:
/// Chat Completions `function.parameters` and flat Responses `parameters`.
#[test]
fn string_omission_for_tools_maps_each_tool_schema() {
    let tools = json!([
        {
            "type": "function",
            "function": {
                "name": "spawn",
                "parameters": {
                    "type": "object",
                    "properties": {"sessionID": {"type": "string"}}
                }
            }
        },
        {
            "type": "function",
            "name": "spawn_flat",
            "parameters": {
                "type": "object",
                "properties": {"sessionID": {"type": "string"}}
            }
        }
    ]);
    let out = inject_optional_string_omission_for_tools(&tools);
    assert_eq!(
        out[0]["function"]["parameters"]["properties"]["sessionID"]["type"],
        json!(["string", "null"])
    );
    assert_eq!(
        out[1]["parameters"]["properties"]["sessionID"]["type"],
        json!(["string", "null"])
    );
}

/// A sibling `$ref`/`const`/composition keyword is evaluated alongside the
/// widened `type`/`enum` and can still forbid `null`, and a composed root
/// can require a property outside the plain `required` list. Widening
/// either shape advertises a sentinel the schema itself rejects, so both
/// passes leave them byte-identical; a plain sibling still widens.
#[test]
fn omission_sentinel_skips_ref_const_and_composed_schemas() {
    for blocker in [
        json!({"$ref": "#/$defs/mode"}),
        json!({"const": "a"}),
        json!({"allOf": [{"enum": ["a"]}]}),
        json!({"anyOf": [{"enum": ["a"]}]}),
        json!({"oneOf": [{"enum": ["a"]}]}),
        json!({"not": {"type": "null"}}),
        json!({"if": {"type": "null"}, "then": false}),
    ] {
        let mut prop = json!({"type": "string", "enum": ["a"]});
        prop.as_object_mut()
            .unwrap()
            .extend(blocker.as_object().unwrap().clone());
        let schema = json!({
            "type": "object",
            "properties": {"mode": prop},
            "$defs": {"mode": {"enum": ["a"]}}
        });
        assert_eq!(
            inject_optional_enum_omission_sentinel(&schema),
            schema,
            "enum blocker {blocker}"
        );

        let mut prop = json!({"type": "string"});
        prop.as_object_mut()
            .unwrap()
            .extend(blocker.as_object().unwrap().clone());
        let schema = json!({
            "type": "object",
            "properties": {"mode": prop},
            "$defs": {"mode": {"type": "string"}}
        });
        assert_eq!(
            inject_optional_string_omission_sentinel(&schema),
            schema,
            "string blocker {blocker}"
        );
    }

    // Required only through a root `allOf`, or constrained by a root
    // `$ref`: not optional, whatever the plain `required` list says.
    for root in [
        json!({"allOf": [{"required": ["mode"]}]}),
        json!({"$ref": "#/$defs/tool"}),
        json!({"enum": [{"mode": "a"}]}),
    ] {
        let mut schema = json!({
            "type": "object",
            "properties": {"mode": {"type": "string", "enum": ["a"]}},
            "$defs": {"tool": {"required": ["mode"]}}
        });
        schema
            .as_object_mut()
            .unwrap()
            .extend(root.as_object().unwrap().clone());
        assert_eq!(
            inject_optional_enum_omission_sentinel(&schema),
            schema,
            "root blocker {root}"
        );
    }

    // A plain optional property in the same shape still widens.
    let plain = json!({
        "type": "object",
        "properties": {"mode": {"type": "string", "enum": ["a"], "pattern": "^a$"}}
    });
    assert_eq!(
        inject_optional_enum_omission_sentinel(&plain)["properties"]["mode"]["enum"],
        json!(["a", null])
    );
}

/// Widening mutates in place and reports whether it changed anything:
/// the first pass changes, a second pass over the widened property is a
/// no-op reporting `false` (no duplicate `null`, no repeated note), and
/// an already-widened property reports `false` from the start.
#[test]
fn widening_in_place_reports_change_and_is_idempotent() {
    let mut prop = json!({
        "type": "string",
        "enum": ["local", "remote"],
        "description": "Where",
        "nested": {"deep": [1, 2, 3]}
    });
    let map = prop.as_object_mut().unwrap();
    assert!(widen_property_for_null_omission_in_place(map));
    assert_eq!(prop["enum"], json!(["local", "remote", null]));
    assert_eq!(prop["type"], json!(["string", "null"]));
    assert_eq!(
        prop["description"],
        json!("Where (null = omit this parameter)")
    );
    assert_eq!(prop["nested"], json!({"deep": [1, 2, 3]}));

    let widened = prop.clone();
    assert!(!widen_property_for_null_omission_in_place(
        prop.as_object_mut().unwrap()
    ));
    assert_eq!(prop, widened);

    let mut string_prop = json!({"type": ["string"]});
    assert!(widen_string_property_for_null_omission_in_place(
        string_prop.as_object_mut().unwrap()
    ));
    assert_eq!(string_prop["type"], json!(["string", "null"]));
    let widened = string_prop.clone();
    assert!(!widen_string_property_for_null_omission_in_place(
        string_prop.as_object_mut().unwrap()
    ));
    assert_eq!(string_prop, widened);
}

/// `tool_id_replaces_illegal_chars_and_keeps_them_all` — one `_` per
/// illegal character, legal characters preserved in order.
#[test]
fn tool_id_replaces_illegal_chars_and_keeps_them_all() {
    assert_eq!(sanitize_tool_id(Some("call.1:2/x-y_z")), "call_1_2_x-y_z");
    assert_eq!(sanitize_tool_id(Some("toolu_01ABC")), "toolu_01ABC");
}

/// `tool_id_falls_back_to_tool_uuid_when_empty` — absent or empty ids get
/// `tool_<32 hex>`, which is legal on the Anthropic wire.
#[test]
fn tool_id_falls_back_to_tool_uuid_when_empty() {
    for missing in [None, Some("")] {
        let id = sanitize_tool_id(missing);
        assert!(id.starts_with("tool_"), "{id}");
        assert_eq!(id.len(), "tool_".len() + 36, "{id}");
        assert!(
            id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "{id}"
        );
    }
}

/// `empty_reasoning_content_injected_only_when_replay_is_required` —
/// DeepSeek V4 gets the explicit `""`; a non-replay upstream does not, and
/// the legacy `deepseek-r1` family keeps its inverse (no-replay) contract.
#[test]
fn empty_reasoning_content_injected_only_when_replay_is_required() {
    let messages = json!([
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": null, "tool_calls": [
            {"id": "call_1", "type": "function", "function": {"name": "f", "arguments": "{}"}}
        ]},
        {"role": "tool", "tool_call_id": "call_1", "content": "ok"}
    ]);

    let deepseek = inject_empty_reasoning_content_for_tool_calls(
        &messages,
        "deepseek",
        "deepseek-v4.1-flash-free",
    );
    assert_eq!(deepseek[1]["reasoning_content"], json!(""));
    assert_eq!(deepseek[0], messages[0]);
    assert_eq!(deepseek[2], messages[2]);

    let openai = inject_empty_reasoning_content_for_tool_calls(&messages, "openai", "gpt-5");
    assert_eq!(openai, messages);

    let legacy_reasoner =
        inject_empty_reasoning_content_for_tool_calls(&messages, "deepseek", "deepseek-r1");
    assert_eq!(legacy_reasoner, messages);

    // An assistant turn that already carries the key is untouched, even empty.
    let mut present = messages.clone();
    present[1]["reasoning_content"] = json!("thought");
    let kept = inject_empty_reasoning_content_for_tool_calls(
        &present,
        "deepseek",
        "deepseek-v4.1-flash-free",
    );
    assert_eq!(kept[1]["reasoning_content"], json!("thought"));
}

/// The wire pass gates each half to its upstream format: sentinels only on
/// the Responses wire, the reasoning injection only on plain OpenAI.
#[test]
fn wire_pass_gates_sentinels_and_reasoning_to_their_formats() {
    let body = json!({
        "tools": [{
            "type": "function",
            "name": "agent",
            "parameters": {
                "type": "object",
                "properties": {"isolation": {"type": "string", "enum": ["local"]}}
            }
        }],
        "messages": [
            {"role": "assistant", "content": null, "tool_calls": [
                {"id": "call_1", "type": "function", "function": {"name": "f", "arguments": "{}"}}
            ]}
        ]
    });

    let mut responses = body.clone();
    assert!(normalize_request_for_wire_in_place(
        &mut responses,
        true,
        false,
        "openai",
        "gpt-5-codex"
    ));
    assert_eq!(
        responses["tools"][0]["parameters"]["properties"]["isolation"]["enum"],
        json!(["local", null])
    );
    // OpenAI Responses is a reasoning-replay upstream in its own right; at any
    // rate the injection is OpenAI-wire only.
    assert_eq!(responses["messages"], body["messages"]);

    let mut chat = body.clone();
    assert!(normalize_request_for_wire_in_place(
        &mut chat,
        false,
        true,
        "deepseek",
        "deepseek-v4.1-flash-free"
    ));
    assert_eq!(chat["tools"], body["tools"]);
    assert_eq!(chat["messages"][0]["reasoning_content"], json!(""));

    // A Claude body changes nothing here (its wire is handled separately).
    let mut claude = body.clone();
    assert!(!normalize_request_for_wire_in_place(
        &mut claude,
        false,
        false,
        "anthropic",
        "claude-sonnet-4-5"
    ));
    assert_eq!(claude, body);
}

/// The in-place wire pass must produce exactly what composing the
/// individual in-place passes in the old order produces, on a catalogue that exercises every pass: string
/// numerics, `default`, lookaround patterns, opaque objects, non-string
/// descriptions, optional enum/string properties, nested + flat + Gemini
/// tool shapes, and a reasoning-replay message history.
#[test]
fn wire_pass_in_place_matches_individual_passes() {
    let body = json!({
        "tools": [
            {"type": "function", "function": {
                "name": "read", "description": 42,
                "parameters": {"type": "object", "properties": {
                    "path": {"type": "string", "pattern": "(?=x)y", "default": "a"},
                    "limit": {"type": "integer", "minimum": "1", "maximum": "10.5"},
                    "mode": {"type": "string", "enum": ["fast", "slow"]},
                    "note": {"type": "string"},
                    "opts": {"type": "object"},
                    "tags": {"type": "array", "items": {"type": "string"},
                             "minItems": "0", "contains": {"type": "string"},
                             "minContains": "1"}
                }, "required": ["path"]}
            }},
            {"type": "function", "name": "flat", "description": null,
             "parameters": {"type": "object", "properties": {
                 "choice": {"enum": ["a"]},
                 "label": {"type": "string", "default": "x"}
             }}},
            {"functionDeclarations": [{"name": "gem", "description": true,
             "parameters": {"type": "object", "properties": {
                 "n": {"type": "number", "multipleOf": "0.5"}}}}]},
            {"type": "function", "function": {"name": "clean", "description": "ok",
             "parameters": {"type": "object", "properties": {
                 "q": {"type": "string"}}, "required": ["q"],
                 "additionalProperties": false}}}
        ],
        "messages": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": null, "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "f", "arguments": "{}"}}]}
        ]
    });

    for (responses, openai, provider, model) in [
        (true, false, "openai", "gpt-5-codex"),
        (false, true, "deepseek", "deepseek-v4.1-flash-free"),
        (false, false, "anthropic", "claude-sonnet-4-5"),
    ] {
        // Reference: the individual passes composed in the same order.
        let mut expected = body.clone();
        let mut tools = expected["tools"].clone();
        if responses {
            tools = inject_optional_string_omission_for_tools(&tools);
        }
        tools = coerce_tool_schemas(&tools);
        tools = sanitize_tool_descriptions(&tools);
        if responses {
            tools = inject_optional_enum_omission_for_tools(&tools);
        }
        expected["tools"] = tools;
        if openai {
            expected["messages"] =
                inject_empty_reasoning_content_for_tool_calls(&expected["messages"], provider, model);
        }

        let mut actual = body.clone();
        let changed =
            normalize_request_for_wire_in_place(&mut actual, responses, openai, provider, model);
        assert_eq!(actual, expected, "responses={responses} openai={openai}");
        assert_eq!(changed, actual != body, "changed flag responses={responses}");
    }
}
