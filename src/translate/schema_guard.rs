//! Tool-schema sanitisation — parity with
//! `open-sse/translator/helpers/schemaCoercion.ts` at EDGE `e5853e43`.
//!
//! Upstream runs `coerceToolSchemas()` then `sanitizeToolDescriptions()` on
//! every translated body (`open-sse/translator/index.ts:830-833` and `:853-855`)
//! before the request is serialised. Four behaviours carry the actual weight,
//! because each one turns a whole-request 400 into a served request:
//!
//! 1. numeric schema constraints arrive as *strings* (`minItems: "1"`) from
//!    IDE/SDK tool generators and are rejected by strict-mode upstreams;
//! 2. `minContains`/`maxContains` arrive as strings the same way;
//! 3. `pattern` values using lookaround or `\p{…}` are rejected outright by
//!    the OpenAI/Codex Responses validator ("regex lookaround is not
//!    supported");
//! 4. `default` causes upstream models to eagerly inject fields the caller
//!    meant to omit.
//!
//! `keepOpaqueObjectSchemasOpen` additionally keeps `{"type":"object"}` schemas
//! legal by giving them an explicit open shape.
//!
//! `normalizeClaudeToolInputSchema` covers the fifth: Anthropic refuses a tool
//! whose `input_schema` *root* carries `anyOf`/`oneOf`/`allOf` outright
//! (`input_schema does not support oneOf, allOf, or anyOf at the top level`),
//! and MCP clients emit exactly that. Upstream rewrites it on the Claude wire
//! only (`open-sse/executors/base.ts:1137` → `sanitizeClaudeToolSchemas`).
//!
//! Deliberately **not** ported: the singleton `anyOf`/`oneOf` collapse and the
//! `required`-name repair some of the earlier gap drafts invented — neither
//! exists upstream, and both can discard caller constraints. Root-union
//! flattening is a different operation: it only fires where Anthropic would
//! otherwise refuse the whole request.
//!
//! Pure functions only. No `AppState`, no logging, no I/O.

use fancy_regex::Regex;
use once_cell::sync::Lazy;
use serde_json::{Map, Value};
use uuid::Uuid;

/// `schemaCoercion.ts:19-25` — integer-count fields that must stay inside
/// JavaScript's safe-integer range when a string is coerced to a number.
const SIZE_LIMIT_FIELDS: [&str; 6] = [
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "minProperties",
    "maxProperties",
];

/// `schemaCoercion.ts:27-34`.
const NUMERIC_FIELDS: [&str; 9] = [
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "multipleOf",
];

/// `schemaValueShapes.ts` — string counts under `contains`.
const CONTAINS_COUNT_FIELDS: [&str; 2] = ["minContains", "maxContains"];

/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// Object-map keywords whose *values* are themselves schemas.
const OBJECT_MAP_FIELDS: [&str; 5] = [
    "properties",
    "patternProperties",
    "definitions",
    "$defs",
    "dependentSchemas",
];

/// Single-slot keywords holding a schema.
const SINGLE_SCHEMA_FIELDS: [&str; 12] = [
    "items",
    "contains",
    "additionalProperties",
    "unevaluatedProperties",
    "propertyNames",
    "not",
    "if",
    "then",
    "else",
    "additionalItems",
    "contentSchema",
    "unevaluatedItems",
];

/// Array-of-schemas keywords.
const SCHEMA_ARRAY_FIELDS: [&str; 4] = ["prefixItems", "anyOf", "oneOf", "allOf"];

fn is_plain_object(value: &Value) -> bool {
    value.is_object()
}

/// `coerceNumericString` — `"5"` → `5`, `"10.5"` → `10.5`, `"abc"` → unchanged.
///
/// Mirrors JavaScript `Number(trimmed)` for the forms a JSON Schema numeric
/// keyword can plausibly carry (decimal with optional fraction/exponent). Hex
/// and `Infinity` literals are intentionally not accepted: they are not schema
/// values, and parsing them would rewrite caller data.
fn coerce_numeric_string(field: &str, value: &Value) -> Value {
    let Some(text) = value.as_str() else {
        return value.clone();
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return value.clone();
    }
    if !is_decimal_number(trimmed) {
        return value.clone();
    }
    let Ok(parsed) = trimmed.parse::<f64>() else {
        return value.clone();
    };
    if !parsed.is_finite() {
        return value.clone();
    }
    if SIZE_LIMIT_FIELDS.contains(&field) && parsed.abs() > MAX_SAFE_INTEGER {
        return value.clone();
    }
    number_value(parsed)
}

/// `^[+-]?(digits[.digits?] | .digits)([eE][+-]?digits)?$`
fn is_decimal_number(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut int_digits = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        int_digits += 1;
    }
    let mut frac_digits = 0usize;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            frac_digits += 1;
        }
    }
    if int_digits == 0 && frac_digits == 0 {
        return false;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let mut exp_digits = 0usize;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            exp_digits += 1;
        }
        if exp_digits == 0 {
            return false;
        }
    }
    i == bytes.len()
}

/// Build the narrowest JSON number for a parsed value: integral values stay
/// integers so `json!` comparisons and upstream validators see `5`, not `5.0`.
fn number_value(parsed: f64) -> Value {
    if parsed.fract() == 0.0 && parsed.abs() <= MAX_SAFE_INTEGER {
        Value::Number(serde_json::Number::from(parsed as i64))
    } else {
        serde_json::Number::from_f64(parsed).map_or(Value::Null, Value::Number)
    }
}

/// `coerceContainsCount` — `" 0 "` → `0`, `"-1"`/`"1.5"`/`""` unchanged.
fn coerce_contains_count(value: &Value) -> Value {
    let Some(text) = value.as_str() else {
        return value.clone();
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return value.clone();
    }
    match trimmed.parse::<u64>() {
        Ok(count) if (count as f64) <= MAX_SAFE_INTEGER => Value::Number(count.into()),
        _ => value.clone(),
    }
}

/// In-place [`coerce_numeric_string`]: assigns only on a real change, so a
/// clean schema pays no clone per numeric field.
fn coerce_numeric_string_in_place(field: &str, value: &mut Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || !is_decimal_number(trimmed) {
        return false;
    }
    let Ok(parsed) = trimmed.parse::<f64>() else {
        return false;
    };
    if !parsed.is_finite()
        || (SIZE_LIMIT_FIELDS.contains(&field) && parsed.abs() > MAX_SAFE_INTEGER)
    {
        return false;
    }
    *value = number_value(parsed);
    true
}

/// In-place [`coerce_contains_count`].
fn coerce_contains_count_in_place(value: &mut Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    match trimmed.parse::<u64>() {
        Ok(count) if (count as f64) <= MAX_SAFE_INTEGER => {
            *value = Value::Number(count.into());
            true
        }
        _ => false,
    }
}

/// `hasUnsupportedRegexSyntax` — lookaround, or an unescaped `\p{`/`\P{`.
fn has_unsupported_regex_syntax(pattern: &str) -> bool {
    has_lookaround(pattern) || has_unescaped_unicode_property(pattern)
}

/// `\(\?<?[=!]` — `(?=`, `(?!`, `(?<=`, `(?<!`.
fn has_lookaround(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] == b'(' && bytes[i + 1] == b'?' {
            let mut j = i + 2;
            if j < bytes.len() && bytes[j] == b'<' {
                j += 1;
            }
            if j < bytes.len() && (bytes[j] == b'=' || bytes[j] == b'!') {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// `(?<!\\)(?:\\\\)*\\[pP]\{` — a `\p{…}` whose backslash is not itself
/// escaped (an odd run of backslashes before it means it is escaped).
fn has_unescaped_unicode_property(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        // Count the whole backslash run starting here.
        let start = i;
        while i < bytes.len() && bytes[i] == b'\\' {
            i += 1;
        }
        let run = i - start;
        // The final backslash of the run escapes the next byte only when the
        // run length is odd; in that case the next byte is literal, not a
        // unicode-property escape.
        if run % 2 == 1 {
            if i + 1 < bytes.len() && (bytes[i] == b'p' || bytes[i] == b'P') && bytes[i + 1] == b'{'
            {
                return true;
            }
            i += 1; // skip the escaped byte
        }
    }
    false
}

/// `keepOpaqueObjectSchemasOpen` — an object schema with no declared
/// properties gets `properties: {}` and `additionalProperties: true`, and an
/// object schema with an empty `properties` map gets `additionalProperties:
/// true`. An explicit `additionalProperties` is never overridden.
fn keep_opaque_object_schemas_open(schema: &mut Map<String, Value>) -> bool {
    if schema.contains_key("additionalProperties") {
        return false;
    }
    let is_object_schema = schema.get("type").and_then(Value::as_str) == Some("object")
        || schema.get("properties").is_some_and(is_plain_object);
    if !is_object_schema {
        return false;
    }
    let properties_state = schema.get("properties").map(|properties| match properties {
        Value::Object(map) => Some(map.is_empty()),
        _ => None,
    });
    match properties_state {
        // No `properties` at all: declare an empty map and open the object.
        None => {
            schema.insert("properties".into(), Value::Object(Map::new()));
            schema.insert("additionalProperties".into(), Value::Bool(true));
            true
        }
        // `properties: {}` — nothing declared, so the object is opaque.
        Some(Some(true)) => {
            schema.insert("additionalProperties".into(), Value::Bool(true));
            true
        }
        _ => false,
    }
}

/// `coerceSchemaNumericFields` — recursive, copy-on-write.
///
/// Walks the JSON Schema shape once, stripping `default`, dropping
/// unsupported regex syntax from `pattern`, coercing numeric constraints and
/// contains counts, and finally opening opaque object schemas.
pub fn coerce_schema_numeric_fields(schema: &Value) -> Value {
    match schema {
        Value::Array(entries) => {
            Value::Array(entries.iter().map(coerce_schema_numeric_fields).collect())
        }
        Value::Object(object) => {
            let mut result = object.clone();
            result.remove("default");

            if result
                .get("pattern")
                .and_then(Value::as_str)
                .is_some_and(has_unsupported_regex_syntax)
            {
                result.remove("pattern");
            }

            for field in NUMERIC_FIELDS {
                let coerced = result
                    .get(field)
                    .map(|value| coerce_numeric_string(field, value));
                if let Some(coerced) = coerced {
                    result.insert(field.into(), coerced);
                }
            }
            for field in CONTAINS_COUNT_FIELDS {
                let coerced = result.get(field).map(coerce_contains_count);
                if let Some(coerced) = coerced {
                    result.insert(field.into(), coerced);
                }
            }

            for field in OBJECT_MAP_FIELDS {
                let walked = match result.get(field) {
                    Some(Value::Object(map)) => Some(
                        map.iter()
                            .map(|(key, value)| (key.clone(), coerce_schema_numeric_fields(value)))
                            .collect::<Map<String, Value>>(),
                    ),
                    _ => None,
                };
                if let Some(walked) = walked {
                    result.insert(field.into(), Value::Object(walked));
                }
            }
            for field in SINGLE_SCHEMA_FIELDS {
                // `additionalProperties`/`unevaluatedProperties` may be a
                // boolean schema; only recurse into objects, like upstream.
                let is_open_slot =
                    matches!(field, "additionalProperties" | "unevaluatedProperties");
                let recurse = match result.get(field) {
                    Some(value) if is_open_slot => value.is_object(),
                    Some(value) => value.is_object() || value.is_array(),
                    None => false,
                };
                if recurse {
                    let walked = result
                        .get(field)
                        .map(coerce_schema_numeric_fields)
                        .unwrap_or(Value::Null);
                    result.insert(field.into(), walked);
                }
            }
            for field in SCHEMA_ARRAY_FIELDS {
                let walked = match result.get(field) {
                    Some(Value::Array(entries)) => Some(
                        entries
                            .iter()
                            .map(coerce_schema_numeric_fields)
                            .collect::<Vec<Value>>(),
                    ),
                    _ => None,
                };
                if let Some(walked) = walked {
                    result.insert(field.into(), Value::Array(walked));
                }
            }

            keep_opaque_object_schemas_open(&mut result);
            Value::Object(result)
        }
        other => other.clone(),
    }
}

/// `sanitizeDescriptionValue` — `null` → `""`, non-string → string form.
fn sanitize_description_value(value: &Value) -> Option<Value> {
    match value {
        Value::Null => Some(Value::String(String::new())),
        Value::String(text) => Some(Value::String(text.clone())),
        Value::Bool(flag) => Some(Value::String(flag.to_string())),
        Value::Number(number) => Some(Value::String(number.to_string())),
        _ => None,
    }
}

fn apply_description_sanitizer(target: &mut Map<String, Value>) {
    if let Some(description) = target.get("description") {
        if let Some(clean) = sanitize_description_value(description) {
            target.insert("description".into(), clean);
        }
    }
}

/// `sanitizeToolDescription` — one tool, either wire shape.
pub fn sanitize_tool_description(tool: &Value) -> Value {
    let Some(map) = tool.as_object() else {
        return tool.clone();
    };
    let mut result = map.clone();
    if let Some(Value::Object(function)) = result.get("function") {
        if function.contains_key("description") {
            let mut next = function.clone();
            apply_description_sanitizer(&mut next);
            result.insert("function".into(), Value::Object(next));
        }
    } else {
        apply_description_sanitizer(&mut result);
    }
    if let Some(Value::Array(declarations)) = result.get("functionDeclarations") {
        let cleaned: Vec<Value> = declarations
            .iter()
            .map(|declaration| {
                let Some(decl_map) = declaration.as_object() else {
                    return declaration.clone();
                };
                let mut next = decl_map.clone();
                apply_description_sanitizer(&mut next);
                Value::Object(next)
            })
            .collect();
        result.insert("functionDeclarations".into(), Value::Array(cleaned));
    }
    Value::Object(result)
}

/// `coerceToolSchemas` — applies schema coercion to whichever tool shape the
/// body carries: Chat Completions (`function.parameters`), Responses
/// (`parameters` / `input_schema` flat), and Gemini
/// (`functionDeclarations[].parameters`).
pub fn coerce_tool_schemas(tools: &Value) -> Value {
    let Some(entries) = tools.as_array() else {
        return tools.clone();
    };
    let coerced: Vec<Value> = entries
        .iter()
        .map(|tool| {
            let Some(map) = tool.as_object() else {
                return tool.clone();
            };
            let mut result = map.clone();

            // Chat Completions: schema lives under `function.parameters`.
            let nested_params = match result.get("function") {
                Some(Value::Object(function)) => function
                    .get("parameters")
                    .map(coerce_schema_numeric_fields)
                    .map(|parameters| (function.clone(), parameters)),
                _ => None,
            };
            if let Some((function, parameters)) = nested_params {
                let mut next = function;
                next.insert("parameters".into(), parameters);
                result.insert("function".into(), Value::Object(next));
            }
            // Claude: `input_schema` sits at the tool's top level.
            let input_schema = result.get("input_schema").map(coerce_schema_numeric_fields);
            if let Some(input_schema) = input_schema {
                result.insert("input_schema".into(), input_schema);
            }
            // Responses: a flat `parameters` key, but never when the tool is in
            // the nested `function` shape (that case was handled above).
            let nested_function = result.get("function").is_some_and(Value::is_object);
            if !nested_function {
                let flat_parameters = result.get("parameters").map(coerce_schema_numeric_fields);
                if let Some(flat_parameters) = flat_parameters {
                    result.insert("parameters".into(), flat_parameters);
                }
            }
            // Gemini: declarations nest one level deeper.
            let declarations = match result.get("functionDeclarations") {
                Some(Value::Array(declarations)) => Some(
                    declarations
                        .iter()
                        .map(|declaration| {
                            let Some(decl_map) = declaration.as_object() else {
                                return declaration.clone();
                            };
                            let mut next = decl_map.clone();
                            let parameters =
                                decl_map.get("parameters").map(coerce_schema_numeric_fields);
                            if let Some(parameters) = parameters {
                                next.insert("parameters".into(), parameters);
                            }
                            Value::Object(next)
                        })
                        .collect::<Vec<Value>>(),
                ),
                _ => None,
            };
            if let Some(declarations) = declarations {
                result.insert("functionDeclarations".into(), Value::Array(declarations));
            }
            Value::Object(result)
        })
        .collect();
    Value::Array(coerced)
}

/// `schemaCoercion.ts:712` — composition keywords Anthropic refuses at the
/// *root* of a tool `input_schema`. Nested occurrences are legal and are never
/// touched.
const CLAUDE_ROOT_UNION_KEYWORDS: [&str; 3] = ["anyOf", "oneOf", "allOf"];

/// `claudeUnionBranchCanBeObject` — a branch may contribute properties when it
/// declares no type, or a type that includes `object`.
fn claude_union_branch_can_be_object(branch: &Map<String, Value>) -> bool {
    match branch.get("type") {
        None => true,
        Some(Value::String(kind)) => kind == "object",
        Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind.as_str() == Some("object")),
        Some(_) => false,
    }
}

/// `mergeClaudeRequired` — append unseen string names from a branch's
/// `required` list.
fn merge_claude_required(target: &mut Vec<Value>, seen: &mut Vec<String>, branch: &Value) {
    let Some(names) = branch.as_array() else {
        return;
    };
    for name in names {
        let Some(name) = name.as_str() else { continue };
        if seen.iter().any(|known| known == name) {
            continue;
        }
        seen.push(name.to_string());
        target.push(Value::String(name.to_string()));
    }
}

/// `hasRootLevelSchemaUnion` — whether Anthropic would reject this root shape.
pub fn has_root_level_schema_union(schema: &Value) -> bool {
    let Some(map) = schema.as_object() else {
        return false;
    };
    CLAUDE_ROOT_UNION_KEYWORDS
        .iter()
        .any(|keyword| map.contains_key(*keyword))
}

/// `normalizeClaudeToolInputSchema` — flatten a root-level `anyOf`/`oneOf`/
/// `allOf` into a plain object schema.
///
/// Anthropic refuses a tool whose `input_schema` root carries a composition
/// keyword with `input_schema does not support oneOf, allOf, or anyOf at the
/// top level` — before inference, so combo failover cannot recover. Object-
/// compatible branches contribute their `properties` (first branch wins a name
/// collision), the root is pinned to `type: "object"`, and only `allOf` — whose
/// branches all apply at once — contributes `required`; `anyOf`/`oneOf`
/// requirements are alternatives, so promoting them would reject calls the
/// original schema accepts.
pub fn normalize_claude_tool_input_schema(schema: &Value) -> Value {
    if !has_root_level_schema_union(schema) {
        return schema.clone();
    }
    let Some(source) = schema.as_object() else {
        return schema.clone();
    };
    let mut result = source.clone();
    let mut properties = match source.get("properties") {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    let mut required: Vec<Value> = Vec::new();
    let mut required_seen: Vec<String> = Vec::new();
    if let Some(names) = source.get("required") {
        merge_claude_required(&mut required, &mut required_seen, names);
    }

    for keyword in CLAUDE_ROOT_UNION_KEYWORDS {
        let Some(branches) = result.remove(keyword) else {
            continue;
        };
        let Some(branches) = branches.as_array() else {
            continue;
        };
        for branch in branches {
            let Some(branch) = branch.as_object() else {
                continue;
            };
            if !claude_union_branch_can_be_object(branch) {
                continue;
            }
            if let Some(Value::Object(branch_properties)) = branch.get("properties") {
                for (name, property_schema) in branch_properties {
                    if !properties.contains_key(name) {
                        properties.insert(name.clone(), property_schema.clone());
                    }
                }
            }
            if keyword == "allOf" {
                if let Some(names) = branch.get("required") {
                    merge_claude_required(&mut required, &mut required_seen, names);
                }
            }
        }
    }

    result.insert("type".into(), Value::String("object".into()));
    result.insert("properties".into(), Value::Object(properties));
    if !required.is_empty() {
        result.insert("required".into(), Value::Array(required));
    }
    Value::Object(result)
}

/// `sanitizeClaudeToolSchemas` — Anthropic refuses a tool whose `input_schema`
/// root carries `anyOf`/`oneOf`/`allOf`, which MCP and agent clients routinely
/// emit. Upstream rewrites those at the executor for the Claude wire
/// (`open-sse/executors/base.ts:1137`), so a single such tool otherwise fails
/// every request carrying the catalogue.
pub fn sanitize_claude_tool_schemas(tools: &Value) -> Value {
    let Some(entries) = tools.as_array() else {
        return tools.clone();
    };
    let sanitized: Vec<Value> = entries
        .iter()
        .map(|tool| {
            let Some(map) = tool.as_object() else {
                return tool.clone();
            };
            let Some(input_schema) = map.get("input_schema") else {
                return tool.clone();
            };
            let mut next = map.clone();
            next.insert(
                "input_schema".into(),
                normalize_claude_tool_input_schema(input_schema),
            );
            Value::Object(next)
        })
        .collect();
    Value::Array(sanitized)
}

/// In-place form of [`coerce_schema_numeric_fields`]: mutates only the
/// fields that actually change and reports whether anything did, so a clean
/// schema costs a walk, not a deep clone of every tool on every request.
fn coerce_schema_numeric_fields_in_place(schema: &mut Value) -> bool {
    match schema {
        Value::Array(entries) => entries
            .iter_mut()
            .map(coerce_schema_numeric_fields_in_place)
            .fold(false, |changed, next| changed || next),
        Value::Object(object) => {
            let mut changed = object.remove("default").is_some();
            if object
                .get("pattern")
                .and_then(Value::as_str)
                .is_some_and(has_unsupported_regex_syntax)
            {
                object.remove("pattern");
                changed = true;
            }
            // One pass over the entries, dispatching on the key. The
            // previous form probed the map ~35 times per schema node
            // (9 numeric + 2 contains + 5 object-map + 12 single-schema +
            // 4 array fields, each a hash lookup, most of them misses);
            // a clean 20-tool catalogue paid that at every node.
            // `type`/`properties`/`additionalProperties` state for the
            // opaque-object rule is gathered in the same pass.
            let mut type_is_object = false;
            let mut properties_state: Option<Option<bool>> = None;
            let mut has_additional_properties = false;
            for (key, value) in object.iter_mut() {
                match key.as_str() {
                    "type" => type_is_object = value.as_str() == Some("object"),
                    "properties" => {
                        properties_state = Some(match value {
                            Value::Object(map) => Some(map.is_empty()),
                            _ => None,
                        });
                        if let Value::Object(map) = value {
                            for entry in map.values_mut() {
                                changed |= coerce_schema_numeric_fields_in_place(entry);
                            }
                        }
                    }
                    "additionalProperties" => {
                        has_additional_properties = true;
                        // May be a boolean schema; only recurse into objects.
                        if value.is_object() {
                            changed |= coerce_schema_numeric_fields_in_place(value);
                        }
                    }
                    "patternProperties" | "definitions" | "$defs" | "dependentSchemas" => {
                        if let Value::Object(map) = value {
                            for entry in map.values_mut() {
                                changed |= coerce_schema_numeric_fields_in_place(entry);
                            }
                        }
                    }
                    "unevaluatedProperties" => {
                        if value.is_object() {
                            changed |= coerce_schema_numeric_fields_in_place(value);
                        }
                    }
                    "items" | "contains" | "propertyNames" | "not" | "if" | "then"
                    | "else" | "additionalItems" | "contentSchema" | "unevaluatedItems" => {
                        if value.is_object() || value.is_array() {
                            changed |= coerce_schema_numeric_fields_in_place(value);
                        }
                    }
                    "prefixItems" | "anyOf" | "oneOf" | "allOf" => {
                        if let Value::Array(entries) = value {
                            for entry in entries {
                                changed |= coerce_schema_numeric_fields_in_place(entry);
                            }
                        }
                    }
                    "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum"
                    | "minLength" | "maxLength" | "minItems" | "maxItems" | "multipleOf" => {
                        changed |= coerce_numeric_string_in_place(key, value);
                    }
                    "minContains" | "maxContains" => {
                        changed |= coerce_contains_count_in_place(value);
                    }
                    _ => {}
                }
            }
            // keep_opaque_object_schemas_open, from the state above.
            if !has_additional_properties
                && (type_is_object || matches!(properties_state, Some(Some(_))))
            {
                match properties_state {
                    None => {
                        object.insert("properties".into(), Value::Object(Map::new()));
                        object.insert("additionalProperties".into(), Value::Bool(true));
                        changed = true;
                    }
                    Some(Some(true)) => {
                        object.insert("additionalProperties".into(), Value::Bool(true));
                        changed = true;
                    }
                    _ => {}
                }
            }
            changed
        }
        _ => false,
    }
}

fn apply_description_sanitizer_in_place(target: &mut Map<String, Value>) -> bool {
    let Some(description) = target.get("description") else {
        return false;
    };
    if description.is_string() {
        // A string description sanitizes to itself; don't clone it to
        // discover that (one allocation per tool per request).
        return false;
    }
    let Some(clean) = sanitize_description_value(description) else {
        return false;
    };
    if clean == *description {
        return false;
    }
    target.insert("description".into(), clean);
    true
}

fn sanitize_tool_description_in_place(tool: &mut Value) -> bool {
    let Some(map) = tool.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    if let Some(Value::Object(function)) = map.get_mut("function") {
        if function.contains_key("description") {
            changed |= apply_description_sanitizer_in_place(function);
        }
    } else {
        changed |= apply_description_sanitizer_in_place(map);
    }
    if let Some(Value::Array(declarations)) = map.get_mut("functionDeclarations") {
        for declaration in declarations {
            if let Some(decl_map) = declaration.as_object_mut() {
                changed |= apply_description_sanitizer_in_place(decl_map);
            }
        }
    }
    changed
}

fn coerce_tool_schemas_in_place(tools: &mut Value) -> bool {
    let Some(entries) = tools.as_array_mut() else {
        return false;
    };
    let mut changed = false;
    for tool in entries {
        let Some(map) = tool.as_object_mut() else {
            continue;
        };
        if let Some(Value::Object(function)) = map.get_mut("function") {
            if let Some(parameters) = function.get_mut("parameters") {
                changed |= coerce_schema_numeric_fields_in_place(parameters);
            }
        }
        if let Some(input_schema) = map.get_mut("input_schema") {
            changed |= coerce_schema_numeric_fields_in_place(input_schema);
        }
        let nested_function = map.get("function").is_some_and(Value::is_object);
        if !nested_function {
            if let Some(parameters) = map.get_mut("parameters") {
                changed |= coerce_schema_numeric_fields_in_place(parameters);
            }
        }
        if let Some(Value::Array(declarations)) = map.get_mut("functionDeclarations") {
            for declaration in declarations {
                if let Some(decl_map) = declaration.as_object_mut() {
                    if let Some(parameters) = decl_map.get_mut("parameters") {
                        changed |= coerce_schema_numeric_fields_in_place(parameters);
                    }
                }
            }
        }
    }
    changed
}

fn sanitize_claude_tool_schemas_in_place(tools: &mut Value) -> bool {
    let Some(entries) = tools.as_array_mut() else {
        return false;
    };
    let mut changed = false;
    for tool in entries {
        let Some(map) = tool.as_object_mut() else {
            continue;
        };
        let Some(input_schema) = map.get("input_schema") else {
            continue;
        };
        if !has_root_level_schema_union(input_schema) {
            continue;
        }
        let normalized = normalize_claude_tool_input_schema(input_schema);
        if normalized != *input_schema {
            map.insert("input_schema".into(), normalized);
            changed = true;
        }
    }
    changed
}

/// Claude-wire variant of [`normalize_request_tool_schemas_in_place`]. Returns
/// `true` when the body's `tools` were rewritten.
pub fn normalize_claude_request_tool_schemas_in_place(body: &mut Value) -> bool {
    let Some(tools) = body.get_mut("tools") else {
        return false;
    };
    sanitize_claude_tool_schemas_in_place(tools)
}

/// Whole-body pass: `coerceToolSchemas` + `sanitizeToolDescriptions`, in the
/// upstream order.
///
/// Returns the body unchanged when it carries no `tools` array, or when the
/// pass would not change anything — only the `tools` array is ever cloned, so a
/// request with clean schemas pays one array clone, not a body clone.
pub fn normalize_request_tool_schemas(body: &Value) -> Value {
    let mut result = body.clone();
    normalize_request_tool_schemas_in_place(&mut result);
    result
}

/// In-place form of [`normalize_request_tool_schemas`]. Returns `true` when the
/// body's `tools` were rewritten.
pub fn normalize_request_tool_schemas_in_place(body: &mut Value) -> bool {
    let Some(tools) = body.get_mut("tools") else {
        return false;
    };
    let mut changed = coerce_tool_schemas_in_place(tools);
    if let Some(entries) = tools.as_array_mut() {
        for entry in entries {
            changed |= sanitize_tool_description_in_place(entry);
        }
    }
    changed
}

// ── Optional-field omission sentinels (Responses strict mode) ──────────────
//
// #7023: Responses strict mode forces every optional tool property into
// `required`, so a model that intends to omit an optional enum (or plain
// string) property has no way to say so. Upstream widens exactly those
// properties to accept `null` — OpenAI's documented nullable-union idiom for
// this strict-mode limitation — and drops the key again response-side. Scope is
// top-level `properties[key]` only: no `items` / `anyOf` / `oneOf` recursion,
// because no caller-visible case beyond `Agent.isolation` is documented.

/// `schemaCoercion.ts:366` — the sentence appended to a widened property.
const NULL_OMISSION_NOTE: &str = "null = omit this parameter";

fn schema_type_includes(type_value: Option<&Value>, wanted: &str) -> bool {
    match type_value {
        Some(Value::String(tag)) => tag == wanted,
        Some(Value::Array(tags)) => tags.iter().any(|tag| tag.as_str() == Some(wanted)),
        _ => false,
    }
}

/// `isPlainStringType` — `"string"` or a one-element `["string"]`.
fn is_plain_string_type(type_value: Option<&Value>) -> bool {
    match type_value {
        Some(Value::String(tag)) => tag == "string",
        Some(Value::Array(tags)) => tags.len() == 1 && tags[0].as_str() == Some("string"),
        _ => false,
    }
}

fn schema_requires(required: Option<&Value>, key: &str) -> bool {
    required
        .and_then(Value::as_array)
        .map(|keys| keys.iter().any(|k| k.as_str() == Some(key)))
        .unwrap_or(false)
}

fn append_null_omission_marker(description: Option<&Value>) -> String {
    match description.and_then(Value::as_str) {
        Some(text) if !text.is_empty() => {
            if text.contains(NULL_OMISSION_NOTE) {
                text.to_string()
            } else {
                format!("{text} ({NULL_OMISSION_NOTE})")
            }
        }
        _ => NULL_OMISSION_NOTE.to_string(),
    }
}

/// `widenTypeWithNull` — `None` when there is no `type` to widen, so a
/// property keeps its original shape instead of gaining `"type": null`.
fn widen_type_with_null(type_value: Option<&Value>) -> Option<Value> {
    match type_value {
        Some(Value::String(tag)) => Some(Value::Array(vec![
            Value::String(tag.clone()),
            Value::String("null".into()),
        ])),
        Some(Value::Array(tags)) => {
            if tags.iter().any(|tag| tag.as_str() == Some("null")) {
                return Some(Value::Array(tags.clone()));
            }
            let mut next = tags.clone();
            next.push(Value::String("null".into()));
            Some(Value::Array(next))
        }
        _ => None,
    }
}

/// `shouldInjectNullOmission` — optional, default-less, enum-valued.
fn should_inject_null_omission(key: &str, prop: &Value, required: Option<&Value>) -> bool {
    let Some(map) = prop.as_object() else {
        return false;
    };
    map.get("enum").map(Value::is_array).unwrap_or(false)
        && !schema_requires(required, key)
        && !map.contains_key("default")
}

/// `shouldInjectStringNullOmission` — optional, default-less, plain string,
/// and not an enum (enums belong to the helper above).
fn should_inject_string_null_omission(key: &str, prop: &Value, required: Option<&Value>) -> bool {
    let Some(map) = prop.as_object() else {
        return false;
    };
    !map.get("enum").map(Value::is_array).unwrap_or(false)
        && is_plain_string_type(map.get("type"))
        && !schema_type_includes(map.get("type"), "null")
        && !schema_requires(required, key)
        && !map.contains_key("default")
}

fn widen_property_for_null_omission(prop: &Map<String, Value>) -> Value {
    let mut widened = prop.clone();
    if let Some(Value::Array(values)) = prop.get("enum") {
        let mut next = values.clone();
        if !next.iter().any(Value::is_null) {
            next.push(Value::Null);
        }
        widened.insert("enum".into(), Value::Array(next));
    }
    if let Some(type_value) = widen_type_with_null(prop.get("type")) {
        widened.insert("type".into(), type_value);
    }
    widened.insert(
        "description".into(),
        Value::String(append_null_omission_marker(prop.get("description"))),
    );
    Value::Object(widened)
}

fn widen_string_property_for_null_omission(prop: &Map<String, Value>) -> Value {
    let mut widened = prop.clone();
    if let Some(type_value) = widen_type_with_null(prop.get("type")) {
        widened.insert("type".into(), type_value);
    }
    widened.insert(
        "description".into(),
        Value::String(append_null_omission_marker(prop.get("description"))),
    );
    Value::Object(widened)
}

/// `injectOptionalEnumOmissionSentinel` — widen the optional, default-less,
/// enum-valued properties of one schema.
pub fn inject_optional_enum_omission_sentinel(schema: &Value) -> Value {
    let Some(map) = schema.as_object() else {
        return schema.clone();
    };
    let Some(Value::Object(properties)) = map.get("properties") else {
        return schema.clone();
    };
    let required = map.get("required");
    let mut next = properties.clone();
    let mut changed = false;
    for (key, prop) in properties {
        if !should_inject_null_omission(key, prop, required) {
            continue;
        }
        let Some(prop_map) = prop.as_object() else {
            continue;
        };
        next.insert(key.clone(), widen_property_for_null_omission(prop_map));
        changed = true;
    }
    if !changed {
        return schema.clone();
    }
    let mut out = map.clone();
    out.insert("properties".into(), Value::Object(next));
    Value::Object(out)
}

/// `injectOptionalEnumOmissionForTools` — the flat Responses tool shape only
/// (`parameters` on the tool itself), matching upstream.
pub fn inject_optional_enum_omission_for_tools(tools: &Value) -> Value {
    let Some(entries) = tools.as_array() else {
        return tools.clone();
    };
    let mut changed = false;
    let next: Vec<Value> = entries
        .iter()
        .map(|tool| {
            let Some(map) = tool.as_object() else {
                return tool.clone();
            };
            let is_flat = map.contains_key("parameters")
                && !map.get("function").map(Value::is_object).unwrap_or(false);
            if !is_flat {
                return tool.clone();
            }
            let Some(parameters) = map.get("parameters") else {
                return tool.clone();
            };
            let widened = inject_optional_enum_omission_sentinel(parameters);
            if widened == *parameters {
                return tool.clone();
            }
            let mut out = map.clone();
            out.insert("parameters".into(), widened);
            changed = true;
            Value::Object(out)
        })
        .collect();
    if !changed {
        return tools.clone();
    }
    Value::Array(next)
}

/// `injectOptionalStringOmissionSentinel` — same treatment for optional,
/// default-less plain string properties (no enum to widen).
pub fn inject_optional_string_omission_sentinel(schema: &Value) -> Value {
    let Some(map) = schema.as_object() else {
        return schema.clone();
    };
    let Some(Value::Object(properties)) = map.get("properties") else {
        return schema.clone();
    };
    let required = map.get("required");
    let mut next = properties.clone();
    let mut changed = false;
    for (key, prop) in properties {
        if !should_inject_string_null_omission(key, prop, required) {
            continue;
        }
        let Some(prop_map) = prop.as_object() else {
            continue;
        };
        next.insert(
            key.clone(),
            widen_string_property_for_null_omission(prop_map),
        );
        changed = true;
    }
    if !changed {
        return schema.clone();
    }
    let mut out = map.clone();
    out.insert("properties".into(), Value::Object(next));
    Value::Object(out)
}

/// `injectOptionalStringOmissionForTools` — both wire shapes: Chat
/// Completions `function.parameters` and the flat Responses `parameters`.
pub fn inject_optional_string_omission_for_tools(tools: &Value) -> Value {
    let Some(entries) = tools.as_array() else {
        return tools.clone();
    };
    let mut changed = false;
    let next: Vec<Value> = entries
        .iter()
        .map(|tool| {
            let Some(map) = tool.as_object() else {
                return tool.clone();
            };
            let mut out = map.clone();
            if let Some(Value::Object(function)) = map.get("function") {
                if let Some(parameters) = function.get("parameters") {
                    let widened = inject_optional_string_omission_sentinel(parameters);
                    if widened != *parameters {
                        let mut function = function.clone();
                        function.insert("parameters".into(), widened);
                        out.insert("function".into(), Value::Object(function));
                        changed = true;
                    }
                }
                return Value::Object(out);
            }
            if let Some(parameters) = map.get("parameters") {
                let widened = inject_optional_string_omission_sentinel(parameters);
                if widened != *parameters {
                    out.insert("parameters".into(), widened);
                    changed = true;
                }
            }
            Value::Object(out)
        })
        .collect();
    if !changed {
        return tools.clone();
    }
    Value::Array(next)
}

/// In-place form of the omission sentinels: widen only the properties that
/// qualify, in the schema that is already there. The copying forms clone
/// the whole tool catalogue per request even when nothing widens.
fn inject_omission_sentinel_in_place(
    schema: &mut Value,
    should_inject: fn(&str, &Value, Option<&Value>) -> bool,
    widen: fn(&Map<String, Value>) -> Value,
) -> bool {
    let Some(map) = schema.as_object_mut() else {
        return false;
    };
    // Decide first (needs `required` + `properties` borrowed together),
    // then apply: widening replaces whole property values.
    let keys: Vec<String> = {
        let required = map.get("required");
        let Some(Value::Object(properties)) = map.get("properties") else {
            return false;
        };
        properties
            .iter()
            .filter(|(key, prop)| should_inject(key, prop, required))
            .map(|(key, _)| key.clone())
            .collect()
    };
    if keys.is_empty() {
        return false;
    }
    let Some(Value::Object(properties)) = map.get_mut("properties") else {
        return false;
    };
    let mut changed = false;
    for key in keys {
        if let Some(prop) = properties.get_mut(&key) {
            if let Some(prop_map) = prop.as_object() {
                let widened = widen(prop_map);
                if widened != *prop {
                    *prop = widened;
                    changed = true;
                }
            }
        }
    }
    changed
}

/// In-place [`inject_optional_enum_omission_for_tools`] (flat shape only).
fn inject_optional_enum_omission_for_tools_in_place(tools: &mut Value) -> bool {
    let Some(entries) = tools.as_array_mut() else {
        return false;
    };
    let mut changed = false;
    for tool in entries {
        let Some(map) = tool.as_object_mut() else {
            continue;
        };
        let is_flat = map.contains_key("parameters")
            && !map.get("function").map(Value::is_object).unwrap_or(false);
        if !is_flat {
            continue;
        }
        if let Some(parameters) = map.get_mut("parameters") {
            changed |= inject_omission_sentinel_in_place(
                parameters,
                should_inject_null_omission,
                widen_property_for_null_omission,
            );
        }
    }
    changed
}

/// In-place [`inject_optional_string_omission_for_tools`] (both shapes).
fn inject_optional_string_omission_for_tools_in_place(tools: &mut Value) -> bool {
    let Some(entries) = tools.as_array_mut() else {
        return false;
    };
    let mut changed = false;
    for tool in entries {
        let Some(map) = tool.as_object_mut() else {
            continue;
        };
        if let Some(Value::Object(function)) = map.get_mut("function") {
            if let Some(parameters) = function.get_mut("parameters") {
                changed |= inject_omission_sentinel_in_place(
                    parameters,
                    should_inject_string_null_omission,
                    widen_string_property_for_null_omission,
                );
            }
            continue;
        }
        if let Some(parameters) = map.get_mut("parameters") {
            changed |= inject_omission_sentinel_in_place(
                parameters,
                should_inject_string_null_omission,
                widen_string_property_for_null_omission,
            );
        }
    }
    changed
}

/// `sanitizeToolDescriptions` — the fork's per-tool sanitizer, mapped.
pub fn sanitize_tool_descriptions(tools: &Value) -> Value {
    let Some(entries) = tools.as_array() else {
        return tools.clone();
    };
    Value::Array(entries.iter().map(sanitize_tool_description).collect())
}

/// `sanitizeToolId` — Anthropic accepts `[a-zA-Z0-9_-]` in `tool_use.id` only.
///
/// Every other character becomes `_` (one for one, so ids stay distinguishable),
/// and an absent or empty id gets the `tool_<uuid>` fallback upstream uses.
pub fn sanitize_tool_id(id: Option<&str>) -> String {
    let sanitized: String = id
        .unwrap_or("")
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        return format!("tool_{}", Uuid::new_v4().to_string().replace('-', "_"));
    }
    sanitized
}

// ── Reasoning replay (DeepSeek/Kimi tool-history contract) ────────────────

/// `reasoningCache.ts:32-53` — providers whose upstream rejects a replayed
/// tool-call turn that carries no `reasoning_content`.
const REASONING_REPLAY_PROVIDERS: [&str; 12] = [
    "deepseek",
    "opencode-go",
    "siliconflow",
    "nebius",
    "deepinfra",
    "sambanova",
    "fireworks",
    "together",
    "kimi-coding",
    "kimi-coding-apikey",
    "xiaomi-mimo",
    "command-code",
];

fn reasoning_regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static reasoning-replay pattern compiles")
}

/// `reasoningCache.ts:72-74` — the explicit contracts.
static K3_REPLAY: Lazy<Regex> = Lazy::new(|| reasoning_regex(r"(?i)(?:^|/)(?:kimi-)?k3(?:$|[.-])"));
static NATIVE_K27_REPLAY: Lazy<Regex> =
    Lazy::new(|| reasoning_regex(r"(?i)(?:^|/)kimi-k2\.7-code(?:$|-)"));
static DEEPSEEK_LEGACY_INVERSE: Lazy<Regex> =
    Lazy::new(|| reasoning_regex(r"(?i)deepseek-reasoner|deepseek-r1"));
static DEEPSEEK_V4_REPLAY: Lazy<Regex> =
    Lazy::new(|| reasoning_regex(r"(?i)deepseek[-/]v4(?:[-.]\d+)?[-.](?:flash|pro)"));

/// `reasoningCache.ts:55-70` — model aliases that carry the same contract.
static REASONING_REPLAY_MODELS: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        r"(?i)deepseek-chat",
        r"(?i)zen/deepseek-v4",
        r"(?i)kimi[-/]k\d",
        r"(?i)qwq",
        r"(?i)qwen.*think",
        r"(?i)glm.*think",
        r"(?i)^mimo[-.]?v\d",
    ]
    .iter()
    .map(|pattern| reasoning_regex(pattern))
    .collect()
});

/// `requiresReasoningReplay` with `thinkingEnabled: true`.
///
/// `allow_legacy_fallback: false` is upstream's `requiresExplicitReasoningReplay`
/// (the gate for injecting an empty `reasoning_content`): only the explicit
/// provider/model contracts count, never the alias table.
fn requires_reasoning_replay(provider: &str, model: &str, allow_legacy_fallback: bool) -> bool {
    // Fast path: every pattern below needs one of these substrings in the
    // model id. Without any of them the only remaining way to match is
    // the provider list (legacy fallback), so skip eleven fancy-regex
    // scans (~9us) on the ordinary request path.
    let model_trimmed = model.trim();
    let model_lower = model_trimmed.to_ascii_lowercase();
    if !["k3", "deepseek", "kimi", "qwq", "think", "mimo"]
        .iter()
        .any(|needle| model_lower.contains(needle))
    {
        return allow_legacy_fallback
            && REASONING_REPLAY_PROVIDERS
                .iter()
                .any(|known| provider.trim().eq_ignore_ascii_case(known));
    }
    let provider = provider.trim().to_ascii_lowercase();
    let model = model_trimmed;
    let matched = |re: &Regex| re.is_match(model).unwrap_or(false);

    if matched(&K3_REPLAY) {
        return true;
    }
    if (provider == "moonshot" || provider == "kimi") && matched(&NATIVE_K27_REPLAY) {
        return true;
    }
    // The DeepSeek legacy reasoner family has the inverse contract.
    if matched(&DEEPSEEK_LEGACY_INVERSE) {
        return false;
    }
    if matched(&DEEPSEEK_V4_REPLAY) {
        return true;
    }
    if !allow_legacy_fallback {
        return false;
    }
    if REASONING_REPLAY_PROVIDERS.contains(&provider.as_str()) {
        return true;
    }
    REASONING_REPLAY_MODELS
        .iter()
        .any(|re| re.is_match(model).unwrap_or(false))
}

/// `injectEmptyReasoningContentForToolCalls` — an assistant turn that replays
/// tool calls with no `reasoning_content` key at all is a 400 on those
/// upstreams; an explicit empty string satisfies the contract.
pub fn inject_empty_reasoning_content_for_tool_calls(
    messages: &Value,
    provider: &str,
    model: &str,
) -> Value {
    if !requires_reasoning_replay(provider, model, true) {
        return messages.clone();
    }
    let Some(entries) = messages.as_array() else {
        return messages.clone();
    };
    let mut changed = false;
    let next: Vec<Value> = entries
        .iter()
        .map(|message| {
            let Some(map) = message.as_object() else {
                return message.clone();
            };
            if map.get("role").and_then(Value::as_str) != Some("assistant") {
                return message.clone();
            }
            let Some(calls) = map.get("tool_calls").and_then(Value::as_array) else {
                return message.clone();
            };
            if calls.is_empty() || map.contains_key("reasoning_content") {
                return message.clone();
            }
            let mut out = map.clone();
            out.insert("reasoning_content".into(), Value::String(String::new()));
            changed = true;
            Value::Object(out)
        })
        .collect();
    if !changed {
        return messages.clone();
    }
    Value::Array(next)
}

/// In-place [`inject_empty_reasoning_content_for_tool_calls`]: the copying
/// form cloned the entire message history per request to add one key to
/// (usually) zero messages.
fn inject_empty_reasoning_content_in_place(
    messages: &mut Value,
    provider: &str,
    model: &str,
) -> bool {
    if !requires_reasoning_replay(provider, model, true) {
        return false;
    }
    let Some(entries) = messages.as_array_mut() else {
        return false;
    };
    let mut changed = false;
    for message in entries {
        let Some(map) = message.as_object_mut() else {
            continue;
        };
        if map.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let has_calls = map
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|calls| !calls.is_empty());
        if !has_calls || map.contains_key("reasoning_content") {
            continue;
        }
        map.insert("reasoning_content".into(), Value::String(String::new()));
        changed = true;
    }
    changed
}

/// Format-aware pre-serialisation pass — `translator/index.ts:824-843`.
///
/// Upstream fixes the order and the gates: string sentinels run **before**
/// `coerceToolSchemas`, enum sentinels **after** `sanitizeToolDescriptions`,
/// and both only when the target is the Responses wire; the empty-reasoning
/// injection runs only for a plain OpenAI target (the injector itself gates
/// on the legacy-inclusive replay contract, so a `deepseek-r1` upstream is
/// left alone). Coercion + description sanitising stay unconditional (every
/// provider, as before).
pub fn normalize_request_for_wire_in_place(
    body: &mut Value,
    responses_wire: bool,
    openai_wire: bool,
    provider: &str,
    model: &str,
) -> bool {
    // Every pass runs in place on the body's own tools/messages. The
    // previous form cloned the tool catalogue twice up front, then each
    // pass deep-cloned it again (coerce, sanitize, both sentinels), then
    // deep-compared — ~1.2ms for a clean 20-tool catalogue that needed no
    // changes at all. Pass order and gates are unchanged.
    let mut changed = false;
    if let Some(tools) = body.get_mut("tools") {
        if responses_wire {
            changed |= inject_optional_string_omission_for_tools_in_place(tools);
        }
        changed |= coerce_tool_schemas_in_place(tools);
        if let Some(entries) = tools.as_array_mut() {
            for entry in entries {
                changed |= sanitize_tool_description_in_place(entry);
            }
        }
        if responses_wire {
            changed |= inject_optional_enum_omission_for_tools_in_place(tools);
        }
    }
    if openai_wire {
        if let Some(messages) = body.get_mut("messages") {
            changed |= inject_empty_reasoning_content_in_place(messages, provider, model);
        }
    }
    changed
}
