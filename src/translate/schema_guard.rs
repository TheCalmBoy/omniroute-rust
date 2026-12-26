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

use std::collections::HashSet;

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

/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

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
/// Coerce a numeric string in place: assigns only on a real change, so a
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

/// Coerce a contains-count in place.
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

/// A non-string tool description coerces to its string form; structured
/// values (object/array) have no string form and are left alone.
fn sanitize_description_value(value: &Value) -> Option<Value> {
    match value {
        Value::Null => Some(Value::String(String::new())),
        Value::String(text) => Some(Value::String(text.clone())),
        Value::Bool(flag) => Some(Value::String(flag.to_string())),
        Value::Number(number) => Some(Value::String(number.to_string())),
        _ => None,
    }
}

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
fn merge_claude_required(target: &mut Vec<Value>, seen: &mut HashSet<String>, branch: &Value) {
    let Some(names) = branch.as_array() else {
        return;
    };
    for name in names {
        let Some(name) = name.as_str() else { continue };
        // Hash lookup, not a scan of everything emitted so far: a wide
        // `required` list (root plus every `allOf` branch) made the
        // dedup quadratic in attacker-controlled width.
        if seen.contains(name) {
            continue;
        }
        seen.insert(name.to_string());
        target.push(Value::String(name.to_string()));
    }
}

/// `hasRootLevelSchemaUnion` — whether Anthropic would reject this root shape.
fn has_root_level_schema_union(schema: &Value) -> bool {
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
/// compatible branches contribute their `properties`, `patternProperties`
/// and `dependentSchemas` maps (first branch wins a name collision), the
/// root is pinned to `type: "object"`, and only `allOf` — whose branches
/// all apply at once — contributes `required`/`dependentRequired`;
/// `anyOf`/`oneOf` requirements are alternatives, so promoting them would
/// reject calls the original schema accepts.
/// In-place form: the copying form cloned the whole schema, then its
/// `properties` map again, then every contributed branch property, and
/// the caller deep-compared the result against the original to learn
/// what the union check already knew. Here the union branches are
/// removed (owned) and their property schemas moved into the root map;
/// a union-free schema is not touched at all. Field order matches the
/// copying form: `type` is inserted before a missing `properties`, and
/// a merged `required` last.
pub(crate) fn normalize_claude_tool_input_schema_in_place(schema: &mut Value) -> bool {
    if !has_root_level_schema_union(schema) {
        return false;
    }
    let Some(source) = schema.as_object_mut() else {
        return false;
    };
    let mut required: Vec<Value> = Vec::new();
    let mut required_seen: HashSet<String> = HashSet::new();
    if let Some(names) = source.get("required") {
        merge_claude_required(&mut required, &mut required_seen, names);
    }

    // Remove the unions first (in keyword order, which decides
    // first-branch-wins) so branch properties can be moved while the
    // root `properties` map is borrowed mutably.
    let mut unions: Vec<(&str, Value)> = Vec::new();
    for keyword in CLAUDE_ROOT_UNION_KEYWORDS {
        if let Some(branches) = source.remove(keyword) {
            unions.push((keyword, branches));
        }
    }

    source.insert("type".into(), Value::String("object".into()));
    if !matches!(source.get("properties"), Some(Value::Object(_))) {
        source.insert("properties".into(), Value::Object(Map::new()));
    }
    // Branch contributions are collected first (moved, not
    // cloned) so every root map can be merged with the same
    // root-and-earlier-branches-win rule: `properties`,
    // `patternProperties` and `dependentSchemas` are all
    // name-to-schema maps, and dropping the latter two silently
    // widened the flattened schema past the branch constraints.
    // `dependentRequired` follows `required`: only `allOf`,
    // whose branches all apply, contributes it.
    let mut branch_maps: Vec<(&str, String, Value)> = Vec::new();
    let mut branch_dependent_required: Vec<(String, Vec<Value>)> = Vec::new();
    for (keyword, branches) in unions {
        let Value::Array(branches) = branches else {
            continue;
        };
        for branch in branches {
            let Value::Object(mut branch) = branch else {
                continue;
            };
            if !claude_union_branch_can_be_object(&branch) {
                continue;
            }
            if keyword == "allOf" {
                if let Some(names) = branch.get("required") {
                    merge_claude_required(&mut required, &mut required_seen, names);
                }
                if let Some(Value::Object(dependent)) = branch.remove("dependentRequired") {
                    for (name, names) in dependent {
                        if let Value::Array(names) = names {
                            branch_dependent_required.push((name, names));
                        }
                    }
                }
            }
            for map_keyword in ["properties", "patternProperties", "dependentSchemas"] {
                if let Some(Value::Object(entries)) = branch.remove(map_keyword) {
                    for (name, entry_schema) in entries {
                        branch_maps.push((map_keyword, name, entry_schema));
                    }
                }
            }
        }
    }
    for (map_keyword, name, entry_schema) in branch_maps {
        if !matches!(source.get(map_keyword), Some(Value::Object(_))) {
            source.insert(map_keyword.into(), Value::Object(Map::new()));
        }
        if let Some(Value::Object(map)) = source.get_mut(map_keyword) {
            // Root and earlier branches win a name collision.
            map.entry(name).or_insert(entry_schema);
        }
    }
    if !branch_dependent_required.is_empty() {
        if !matches!(source.get("dependentRequired"), Some(Value::Object(_))) {
            source.insert("dependentRequired".into(), Value::Object(Map::new()));
        }
        if let Some(Value::Object(dependent)) = source.get_mut("dependentRequired") {
            for (name, names) in branch_dependent_required {
                let entry = dependent
                    .entry(name)
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Value::Array(existing) = entry {
                    let mut seen: HashSet<String> = existing
                        .iter()
                        .filter_map(|value| value.as_str().map(str::to_string))
                        .collect();
                    merge_claude_required(existing, &mut seen, &Value::Array(names));
                }
            }
        }
    }

    if !required.is_empty() {
        source.insert("required".into(), Value::Array(required));
    }
    true
}

/// Coerce schema numeric fields in place: mutates only the
/// fields that actually change and reports whether anything did, so a clean
/// schema costs a walk, not a deep clone of every tool on every request.
pub(crate) fn coerce_schema_numeric_fields_in_place(schema: &mut Value) -> bool {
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
            // (11 numeric + 2 contains + 5 object-map + 12 single-schema +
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
                    | "minLength" | "maxLength" | "minItems" | "maxItems" | "minProperties"
                    | "maxProperties" | "multipleOf" => {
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

pub(crate) fn sanitize_tool_description_in_place(tool: &mut Value) -> bool {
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

pub(crate) fn coerce_tool_schemas_in_place(tools: &mut Value) -> bool {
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
        let Some(input_schema) = map.get_mut("input_schema") else {
            continue;
        };
        changed |= normalize_claude_tool_input_schema_in_place(input_schema);
    }
    changed
}

/// Claude-wire tool-schema pass. Returns
/// `true` when the body's `tools` were rewritten.
pub fn normalize_claude_request_tool_schemas_in_place(body: &mut Value) -> bool {
    let Some(tools) = body.get_mut("tools") else {
        return false;
    };
    sanitize_claude_tool_schemas_in_place(tools)
}

/// Whole-body pass: coerce tool schemas + sanitize descriptions, in place.
/// Returns `true` when the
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

/// The schema's `required` names as a set, built once per schema.
/// Looking each property up in the raw array instead re-scanned the
/// whole list per property — quadratic when both `properties` and
/// `required` are wide, which the request body alone controls.
fn required_name_set(required: Option<&Value>) -> HashSet<&str> {
    required
        .and_then(Value::as_array)
        .map(|keys| keys.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// Append the omission note to `description` in place; `true` iff it
/// changed (a description already carrying the note is left alone).
fn append_null_omission_marker_in_place(prop: &mut Map<String, Value>) -> bool {
    match prop.get_mut("description") {
        Some(Value::String(text)) if !text.is_empty() => {
            if text.contains(NULL_OMISSION_NOTE) {
                false
            } else {
                text.push_str(" (");
                text.push_str(NULL_OMISSION_NOTE);
                text.push(')');
                true
            }
        }
        Some(value) => {
            *value = Value::String(NULL_OMISSION_NOTE.to_string());
            true
        }
        None => {
            prop.insert(
                "description".into(),
                Value::String(NULL_OMISSION_NOTE.to_string()),
            );
            true
        }
    }
}

/// `widenTypeWithNull`, in place — no change when there is no `type` to
/// widen, so a property keeps its original shape instead of gaining
/// `"type": null`, and none when the type already admits `null`.
fn widen_type_with_null_in_place(prop: &mut Map<String, Value>) -> bool {
    match prop.get_mut("type") {
        Some(value @ Value::String(_)) => {
            let Value::String(tag) = std::mem::replace(value, Value::Null) else {
                unreachable!("matched a string type above")
            };
            *value = Value::Array(vec![Value::String(tag), Value::String("null".into())]);
            true
        }
        Some(Value::Array(tags)) => {
            if tags.iter().any(|tag| tag.as_str() == Some("null")) {
                false
            } else {
                tags.push(Value::String("null".into()));
                true
            }
        }
        _ => false,
    }
}

/// Sibling keywords that can still forbid `null` after `type`/`enum` are
/// widened: a `$ref` target, a `const`, or a composition/conditional branch
/// is evaluated alongside the widened keywords, so advertising the sentinel
/// there hands the model a value the schema itself rejects. Keywords that
/// only constrain strings/objects/arrays (`pattern`, `minLength`,
/// `properties`, `items`, …) pass `null` untouched and do not block.
fn has_null_blocking_sibling(map: &Map<String, Value>) -> bool {
    [
        "$ref",
        "$dynamicRef",
        "const",
        "allOf",
        "anyOf",
        "oneOf",
        "not",
        "if",
    ]
    .iter()
    .any(|keyword| map.contains_key(*keyword))
}

/// `shouldInjectNullOmission` — optional, default-less, enum-valued.
pub(crate) fn should_inject_null_omission(
    key: &str,
    prop: &Value,
    required: &HashSet<&str>,
) -> bool {
    let Some(map) = prop.as_object() else {
        return false;
    };
    map.get("enum").map(Value::is_array).unwrap_or(false)
        && !required.contains(key)
        && !map.contains_key("default")
        && !has_null_blocking_sibling(map)
}

/// `shouldInjectStringNullOmission` — optional, default-less, plain string,
/// and not an enum (enums belong to the helper above).
pub(crate) fn should_inject_string_null_omission(
    key: &str,
    prop: &Value,
    required: &HashSet<&str>,
) -> bool {
    let Some(map) = prop.as_object() else {
        return false;
    };
    // Any `enum` key belongs to the enum helper above: widening only the
    // type would leave the enum itself forbidding the sentinel.
    !map.contains_key("enum")
        && is_plain_string_type(map.get("type"))
        && !schema_type_includes(map.get("type"), "null")
        && !required.contains(key)
        && !map.contains_key("default")
        && !has_null_blocking_sibling(map)
}

/// Widen one enum property in place; `true` iff anything changed, so a
/// second pass over an already-widened property reports no change
/// without cloning the property (nested schema included) to compare.
pub(crate) fn widen_property_for_null_omission_in_place(prop: &mut Map<String, Value>) -> bool {
    let mut changed = false;
    if let Some(Value::Array(values)) = prop.get_mut("enum") {
        if !values.iter().any(Value::is_null) {
            values.push(Value::Null);
            changed = true;
        }
    }
    changed |= widen_type_with_null_in_place(prop);
    changed |= append_null_omission_marker_in_place(prop);
    changed
}

/// Widen one plain-string property in place; `true` iff anything changed.
pub(crate) fn widen_string_property_for_null_omission_in_place(
    prop: &mut Map<String, Value>,
) -> bool {
    let mut changed = widen_type_with_null_in_place(prop);
    changed |= append_null_omission_marker_in_place(prop);
    changed
}

/// Widen the optional, default-less properties of one schema that
/// `should_inject` selects, in place.
pub(crate) fn inject_omission_sentinel_in_place(
    schema: &mut Value,
    should_inject: fn(&str, &Value, &HashSet<&str>) -> bool,
    widen: fn(&mut Map<String, Value>) -> bool,
) -> bool {
    let Some(map) = schema.as_object_mut() else {
        return false;
    };
    // A composed/referenced root can require or constrain a property
    // outside the plain `required` list read below (an `allOf` branch's
    // `required`, a `$ref` target's `properties`, a root `enum` of whole
    // objects), so optionality is not decidable from this map alone.
    // Leave such schemas exactly as the caller wrote them.
    if has_null_blocking_sibling(map) || map.contains_key("enum") {
        return false;
    }
    // Decide first (needs `required` + `properties` borrowed together),
    // then apply the widening in place.
    let keys: Vec<String> = {
        let required = required_name_set(map.get("required"));
        let Some(Value::Object(properties)) = map.get("properties") else {
            return false;
        };
        properties
            .iter()
            .filter(|(key, prop)| should_inject(key, prop, &required))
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
        if let Some(prop_map) = properties.get_mut(&key).and_then(Value::as_object_mut) {
            changed |= widen(prop_map);
        }
    }
    changed
}

/// Inject enum-omission sentinels in place (flat shape only).
pub(crate) fn inject_optional_enum_omission_for_tools_in_place(tools: &mut Value) -> bool {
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
                widen_property_for_null_omission_in_place,
            );
        }
    }
    changed
}

/// Inject string-omission sentinels in place (both shapes).
pub(crate) fn inject_optional_string_omission_for_tools_in_place(tools: &mut Value) -> bool {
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
                    widen_string_property_for_null_omission_in_place,
                );
            }
            continue;
        }
        if let Some(parameters) = map.get_mut("parameters") {
            changed |= inject_omission_sentinel_in_place(
                parameters,
                should_inject_string_null_omission,
                widen_string_property_for_null_omission_in_place,
            );
        }
    }
    changed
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

/// Inject empty `reasoning_content` in place: a copying form cloned the
/// entire message history per request to add one key to (usually) zero
/// messages, so only this form exists.
pub(crate) fn inject_empty_reasoning_content_in_place(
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
