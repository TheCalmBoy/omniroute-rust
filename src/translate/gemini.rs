//! `openai ⇄ gemini` translation (parity: `open-sse/translator/openai-to-gemini.ts`
//! + gemini SSE stream → openai chunks).

use serde_json::{json, Value};

use crate::translate::openai_claude::{clamped_param, tool_arguments_object};

// ---------- request: openai → gemini ----------

/// Convert an openai `image_url` part into a gemini part: data URLs become
/// inlineData (base64); http(s) URLs become fileData (fileUri).
pub fn openai_image_to_gemini_part(p: &Value) -> Option<Value> {
    let url = p.pointer("/image_url/url").and_then(|u| u.as_str())?;
    if let Some(rest) = url.strip_prefix("data:") {
        let sep = rest.find(";base64,")?;
        let media = &rest[..sep];
        let data = &rest[sep + ";base64,".len()..];
        return Some(json!({"inlineData": {"mimeType": media, "data": data}}));
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        let path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
        let mime = if path.ends_with(".jpg") || path.ends_with(".jpeg") {
            "image/jpeg"
        } else if path.ends_with(".png") {
            "image/png"
        } else if path.ends_with(".webp") {
            "image/webp"
        } else if path.ends_with(".gif") {
            "image/gif"
        } else if path.ends_with(".heic") {
            "image/heic"
        } else if path.ends_with(".heif") {
            "image/heif"
        } else {
            // Unknown extension: guessing png mislabels the payload.
            return None;
        };
        return Some(json!({"fileData": {"fileUri": url, "mimeType": mime}}));
    }
    None
}

pub fn openai_file_to_gemini_part(p: &Value) -> Option<Value> {
    let file = p.get("file").unwrap_or(p);
    if let Some(value) = file
        .get("file_data")
        .or_else(|| file.get("file_data_url"))
        .and_then(Value::as_str)
    {
        if let Some(rest) = value.strip_prefix("data:") {
            let sep = rest.find(";base64,")?;
            return Some(json!({"inlineData": {
                "mimeType": &rest[..sep],
                "data": &rest[sep + ";base64,".len()..]
            }}));
        }
    }
    if file.get("file_id").is_some() {
        return None;
    }
    let url = file
        .get("file_url")
        .or_else(|| file.get("url"))
        .and_then(Value::as_str)?;
    let lower = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    let mime = if lower.ends_with(".pdf") {
        "application/pdf"
    } else if lower.ends_with(".txt") {
        "text/plain"
    } else if lower.ends_with(".md") {
        "text/markdown"
    } else if lower.ends_with(".csv") {
        "text/csv"
    } else if lower.ends_with(".json") {
        "application/json"
    } else if lower.ends_with(".mp3") {
        "audio/mpeg"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else if lower.ends_with(".mp4") {
        "video/mp4"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else {
        return None;
    };
    Some(json!({"fileData": {"fileUri": url, "mimeType": mime}}))
}

/// One entry of an `allowed_tools` subset, kind included. Matching is
/// kind-aware like the Claude lane: a function subset entry must not
/// keep a same-named custom/server tool (or vice versa) — the client
/// restricted to one kind, the other is an excluded capability that
/// happens to share the name. Server entries match by type, plus name
/// when given; a name-only entry (no type) matches function/custom by
/// name. Blank names/types name nothing and never shadow a real nested
/// name or a server type (validation accepts either spelling).
/// Entries match through a hash set (duplicates collapse) so an
/// offered tool costs a few lookups, never a subset scan per tool.
#[derive(PartialEq, Eq, Hash)]
enum AllowedTool {
    Function(String),
    Custom(String),
    Named(String),
    Server { ty: String, name: Option<String> },
}

fn nonblank_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
}

/// The subset of an `allowed_tools` choice, or `None` when the choice
/// is not a subset restriction. Nameless function/custom/name-only
/// entries name nothing and are dropped here; validation 400s them on
/// the gateway path, and an all-nameless subset fails closed below. A
/// server entry needs no name: its type alone identifies the tool.
fn allowed_tools(body: &Value) -> Option<Vec<AllowedTool>> {
    let tc = body.get("tool_choice")?;
    if tc.get("type").and_then(Value::as_str) != Some("allowed_tools") {
        return None;
    }
    Some(
        tc.get("tools")
            .and_then(Value::as_array)
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|t| {
                        // Every name spelling present must agree,
                        // and any of them can name the entry:
                        // reading only the flat name for a server
                        // entry widened
                        // `{type:web_search,function:{name:other}}`
                        // to every server tool of that type, and
                        // resolving a disagreeing entry flat-first
                        // named a tool it was ambiguous about. A
                        // disagreeing entry names nothing (a server
                        // entry does not fall back to type-only).
                        let mut spellings = [
                            t.get("name"),
                            t.pointer("/function/name"),
                            t.pointer("/custom/name"),
                        ]
                        .into_iter()
                        .filter_map(nonblank_str);
                        let name = spellings.next();
                        if spellings.any(|spelling| Some(&spelling) != name.as_ref()) {
                            return None;
                        }
                        match nonblank_str(t.get("type")).as_deref() {
                            Some("function") => name.map(AllowedTool::Function),
                            Some("custom") => name.map(AllowedTool::Custom),
                            Some(ty) => Some(AllowedTool::Server {
                                ty: ty.to_string(),
                                name,
                            }),
                            None => name.map(AllowedTool::Named),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default(),
    )
}

/// Kind is the `type` discriminator alone: a server-typed tool
/// carrying a `function` container is still a server tool, and a
/// function/name-only entry must not keep it.
fn offered_tool_is_server(tool: &Value) -> bool {
    matches!(
        tool.get("type")
            .and_then(Value::as_str)
            .filter(|ty| !ty.trim().is_empty()),
        Some(ty) if ty != "function" && ty != "custom"
    )
}

fn offered_tool_name(tool: &Value) -> Option<&str> {
    // Any spelling may carry the name (canonical custom tools nest
    // it under `custom.name`); disagreement between spellings is
    // ambiguous and names nothing.
    let mut spellings = [
        tool.get("name"),
        tool.pointer("/function/name"),
        tool.pointer("/custom/name"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .filter(|name| !name.trim().is_empty());
    let name = spellings.next()?;
    spellings.all(|other| other == name).then_some(name)
}

/// Whether the subset keeps one offered tool. Kinds must agree,
/// not just names: a server tool is kept by a type-only entry or
/// one naming it; a function/custom tool by its kind entry or a
/// name-only entry.
fn allowed_tool_kept(
    entries: &std::collections::HashSet<&AllowedTool>,
    tool: &Value,
) -> bool {
    let ty = tool
        .get("type")
        .and_then(Value::as_str)
        .filter(|ty| !ty.trim().is_empty());
    let offered_name = offered_tool_name(tool);
    if offered_tool_is_server(tool) {
        let ty = ty.unwrap_or_default().to_string();
        entries.contains(&AllowedTool::Server {
            ty: ty.clone(),
            name: None,
        }) || offered_name.is_some_and(|name| {
            entries.contains(&AllowedTool::Server {
                ty,
                name: Some(name.to_string()),
            })
        })
    } else {
        // Kind also rides the containers: an untyped tool nesting
        // its name under `custom` is a custom tool, and a hybrid
        // carrying both containers (or the other kind's container
        // beside its `type`) is neither kind cleanly. A
        // kind-restricted entry must not keep either; only a
        // name-only entry, which restricted no kind, may.
        let has_function = tool.get("function").is_some_and(Value::is_object);
        let has_custom = tool.get("custom").is_some_and(Value::is_object);
        let hybrid = (has_function && has_custom)
            || (ty == Some("function") && has_custom)
            || (ty == Some("custom") && has_function);
        let is_custom = ty == Some("custom") || (ty.is_none() && has_custom);
        offered_name.is_some_and(|name| {
            entries.contains(&AllowedTool::Named(name.to_string()))
                || (!hybrid
                    && entries.contains(&if is_custom {
                        AllowedTool::Custom(name.to_string())
                    } else {
                        AllowedTool::Function(name.to_string())
                    }))
        })
    }
}

/// The `allowedFunctionNames` for a subset. Named entries contribute
/// their name (unoffered names stay for the upstream to judge, as
/// before); a type-only server entry contributes the names of the
/// offered server tools it keeps, since the declaration it restricts
/// to is known only from the offered set.
fn allowed_function_names(body: &Value, entries: &[AllowedTool]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    // Hashed dedupe and one offered-tools scan per server type:
    // duplicate entries (or duplicate type-only server entries)
    // must not multiply the work per entry.
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut scanned_types: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for entry in entries {
        match entry {
            AllowedTool::Function(name)
            | AllowedTool::Custom(name)
            | AllowedTool::Named(name) => {
                if seen.insert(name.clone()) {
                    names.push(name.clone());
                }
            }
            AllowedTool::Server {
                name: Some(name), ..
            } => {
                if seen.insert(name.clone()) {
                    names.push(name.clone());
                }
            }
            AllowedTool::Server { ty, name: None } => {
                if !scanned_types.insert(ty.as_str()) {
                    continue;
                }
                if let Some(tools) = body.get("tools").and_then(Value::as_array) {
                    for tool in tools {
                        if offered_tool_is_server(tool)
                            && tool.get("type").and_then(Value::as_str) == Some(ty.as_str())
                        {
                            if let Some(name) = offered_tool_name(tool)
                                .filter(|name| !name.trim().is_empty())
                            {
                                if seen.insert(name.to_string()) {
                                    names.push(name.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    names
}

/// Map an OpenAI `tool_choice` onto Gemini's `functionCallingConfig`.
///
/// The lane used to hardcode `AUTO` for every request: a client that asked
/// for no tools was given the whole toolset, and a client that required one
/// was told the model might not call it.
fn gemini_tool_mode(body: &Value) -> Value {
    match body.get("tool_choice") {
        Some(Value::String(s)) => match s.as_str() {
            "none" => json!({"mode": "NONE"}),
            "required" => json!({"mode": "ANY"}),
            // AUTO keeps the model free to answer in prose when no tool is
            // needed, which is what an OpenAI `tool_choice: "auto"` means.
            _ => json!({"mode": "AUTO"}),
        },
        Some(tc @ Value::Object(_)) => {
            match tc.get("type").and_then(Value::as_str) {
                Some("none") => json!({"mode": "NONE"}),
                Some("auto") => json!({"mode": "AUTO"}),
                Some("allowed_tools") => {
                    let entries = allowed_tools(body).unwrap_or_default();
                    if entries.is_empty() {
                        // No nameable subset: ANY without
                        // allowedFunctionNames would force a call to
                        // any offered tool — the opposite of a
                        // restriction. Fail closed.
                        json!({"mode": "NONE"})
                    } else {
                        // mode:auto may answer in prose. Gemini
                        // rejects allowedFunctionNames under AUTO
                        // (only ANY/VALIDATED accept it); VALIDATED
                        // keeps the may-answer half while enforcing
                        // the subset upstream too, on top of the
                        // declaration prune.
                        let mode = if tc.get("mode").and_then(Value::as_str) == Some("required")
                        {
                            "ANY"
                        } else {
                            "VALIDATED"
                        };
                        let names = allowed_function_names(body, &entries);
                        if names.is_empty() {
                            // A type-only server entry that matched
                            // no offered tool has no declaration
                            // name to list; the declarations were
                            // pruned to nothing, so omitting the
                            // field cannot widen anything.
                            json!({"mode": mode})
                        } else {
                            json!({"mode": mode, "allowedFunctionNames": names})
                        }
                    }
                }
                _ => {
                    // Forced tool, nested or flat spelling.
                    match tc
                        .pointer("/function/name")
                        .or_else(|| tc.get("name"))
                        .and_then(|n| n.as_str())
                        .filter(|n| !n.is_empty())
                    {
                        Some(n) => json!({"mode": "ANY", "allowedFunctionNames": [n]}),
                        None => json!({"mode": "ANY"}),
                    }
                }
            }
        }
        _ => json!({"mode": "AUTO"}),
    }
}

/// Per-schema expansion allowance, in budget units (see below).
pub const MAX_SCHEMA_UNITS: usize = 8192;
/// Whole-request expansion allowance shared by every tool declaration
/// plus `responseSchema` (and, on the Antigravity lane, every
/// declaration plus its `responseSchema`). Sized for large legitimate
/// toolsets — dozens of described tools cost a few hundred units each —
/// while keeping worst-case emitted objects and cloned payload bounded
/// no matter how many declarations a request carries.
pub const MAX_REQUEST_SCHEMA_UNITS: usize = 131_072;
/// Cloned allowlisted payload is charged by approximate serialized
/// size at this rate, so one unit bounds both node count and bytes:
/// total cloned payload stays under units * this many bytes.
const PAYLOAD_BYTES_PER_UNIT: usize = 16;
/// Entries of a `type` array examined per schema node. A legitimate
/// type union has at most the seven JSON Schema kinds; the array is
/// re-scanned per `$ref` expansion copy, so its width must not be
/// attacker-controlled work. Entries past the cap are ignored, like
/// other silent truncation here.
const TYPE_ARRAY_SCAN_CAP: usize = 16;

fn charge_units(budget: &mut usize, units: usize) -> bool {
    if units > *budget {
        *budget = 0;
        false
    } else {
        *budget -= units;
        true
    }
}

fn charge_text(text: &str, budget: &mut usize) -> bool {
    let units = text.len().div_ceil(PAYLOAD_BYTES_PER_UNIT).max(1);
    charge_units(budget, units)
}

/// Charge a verbatim-cloned allowlisted value by its approximate
/// serialized size. The size walk stops as soon as the value is known
/// to be unaffordable, and an unaffordable value exhausts the budget
/// so repeated expansion attempts cannot re-walk it per copy.
fn payload_cost(value: &Value, cap: usize, total: &mut usize) {
    if *total > cap {
        return;
    }
    match value {
        Value::Null | Value::Bool(_) => *total = total.saturating_add(4),
        Value::Number(_) => *total = total.saturating_add(8),
        Value::String(text) => *total = total.saturating_add(text.len() + 2),
        Value::Array(items) => {
            *total = total.saturating_add(2);
            for item in items {
                payload_cost(item, cap, total);
                if *total > cap {
                    return;
                }
            }
        }
        Value::Object(map) => {
            *total = total.saturating_add(2);
            for (key, item) in map {
                *total = total.saturating_add(key.len() + 3);
                payload_cost(item, cap, total);
                if *total > cap {
                    return;
                }
            }
        }
    }
}

fn charge_payload(value: &Value, budget: &mut usize) -> bool {
    let cap = budget.saturating_mul(PAYLOAD_BYTES_PER_UNIT);
    let mut total = 0usize;
    payload_cost(value, cap, &mut total);
    if total > cap {
        *budget = 0;
        return false;
    }
    let units = total.div_ceil(PAYLOAD_BYTES_PER_UNIT).max(1);
    charge_units(budget, units)
}

fn clean_schema(schema: &Value, root: &Value, depth: usize, budget: &mut usize) -> Value {
    // An uncharged stub is only reachable as a single child (root or
    // `items`) of an already-charged node, or with an empty request
    // budget; sibling loops below truncate instead of stubbing each
    // remaining entry, so stubs cannot multiply per counted node.
    if *budget == 0 {
        return json!({"type":"object"});
    }
    *budget -= 1;
    if depth > 32 {
        return json!({"type":"object"});
    }
    let Some(object) = schema.as_object() else { return json!({"type":"object"}); };
    if let Some(reference) = object.get("$ref").and_then(Value::as_str).and_then(|r| r.strip_prefix('#')) {
        // Charge the pointer walk: a long $ref is re-walked per copy.
        if !charge_text(reference, budget) {
            return json!({"type":"object"});
        }
        if let Some(target) = root.pointer(reference) {
            let Value::Object(base) = clean_schema(target, root, depth + 1, budget) else {
                return json!({"type":"object"});
            };
            // Keywords beside `$ref` apply alongside the target (JSON
            // Schema 2020-12): returning the target alone dropped a
            // sibling `required`/`enum`/`default` outright. Clean the
            // siblings by known-key lookup (junk width still costs
            // nothing per copy, every emitted field still charged)
            // and merge them over the target.
            let overlay = clean_schema_keywords(object, root, depth, budget);
            let mut out = merge_cleaned_schema(base, overlay, budget);
            finalize_cleaned_schema(&mut out);
            return Value::Object(out);
        }
    }
    let mut out = clean_schema_keywords(object, root, depth, budget);
    finalize_cleaned_schema(&mut out);
    Value::Object(out)
}

fn finalize_cleaned_schema(out: &mut serde_json::Map<String, Value>) {
    if out.get("type").and_then(Value::as_str).is_some_and(|t| t.eq_ignore_ascii_case("array")) && !out.contains_key("items") {
        out.insert("items".into(), json!({"type":"string"}));
    }
}

/// Depth of `anyOf` nesting inside a variant list, following only
/// `anyOf` edges (merge-created nesting; property nesting is already
/// depth-capped by `clean_schema`). Iterative with an early stop, so
/// measuring a deep tree cannot itself overflow the stack.
fn any_of_depth<'a>(variants: &'a [Value]) -> usize {
    let mut deepest = 1usize;
    let mut stack: Vec<(&'a Value, usize)> = variants.iter().map(|v| (v, 1)).collect();
    while let Some((variant, depth)) = stack.pop() {
        if let Some(inner) = variant.get("anyOf").and_then(Value::as_array) {
            deepest = deepest.max(depth + 1);
            if deepest >= 32 {
                return deepest;
            }
            stack.extend(inner.iter().map(|v| (v, depth + 1)));
        }
    }
    deepest
}

/// Conjoin two `anyOf` lists that both apply (an `anyOf` beside a
/// `oneOf`, a `$ref` target's beside its sibling's, ...). Gemini has
/// one `anyOf` slot and no `allOf`, so one list nests inside every
/// variant of the other: `(A1|A2) ∧ (B1|B2)` becomes
/// `(A1∧(B1|B2)) | (A2∧(B1|B2))`. The direction duplicating less
/// payload wins, the extra copies are charged to the budget, and an
/// unaffordable or over-deep conjunction degrades to the base list
/// alone (budget exhausted, like other truncation here) instead of
/// multiplying output past the charged allowance.
fn conjoin_any_of(a: Vec<Value>, b: Vec<Value>, budget: &mut usize) -> Value {
    // An empty disjunction admits nothing; keeping it keeps the
    // conjunction unsatisfiable instead of widening to the other side.
    if a.is_empty() || b.is_empty() {
        return json!(if a.is_empty() { a } else { b });
    }
    if *budget == 0 || any_of_depth(&a) >= 32 || any_of_depth(&b) >= 32 {
        return json!(a);
    }
    // Cost of each list as the duplicated inner side, with the walk
    // capped at what the budget could pay for that direction.
    let inner_units = |variants: &[Value], outer_len: usize, budget: usize| -> usize {
        let cap = budget
            .saturating_mul(PAYLOAD_BYTES_PER_UNIT)
            / outer_len.saturating_sub(1).max(1);
        let mut total = 2usize;
        for variant in variants {
            payload_cost(variant, cap, &mut total);
            if total > cap {
                break;
            }
        }
        total.div_ceil(PAYLOAD_BYTES_PER_UNIT).max(1)
    };
    let extra_a_outer = (a.len() - 1).saturating_mul(inner_units(&b, a.len(), *budget));
    let extra_b_outer = (b.len() - 1).saturating_mul(inner_units(&a, b.len(), *budget));
    let a_outer = extra_a_outer <= extra_b_outer;
    let extra = if a_outer { extra_a_outer } else { extra_b_outer };
    if extra > 0 && !charge_units(budget, extra) {
        // Unaffordable: budget is now exhausted, so no later copy can
        // re-attempt this conjunction; keep the base list.
        return json!(a);
    }
    let (outer, inner) = if a_outer { (a, b) } else { (b, a) };
    let variants: Vec<Value> = outer
        .into_iter()
        .map(|variant| match variant {
            Value::Object(fields) => {
                let mut overlay = serde_json::Map::new();
                overlay.insert("anyOf".into(), json!(inner.clone()));
                Value::Object(merge_cleaned_schema(fields, overlay, budget))
            }
            _ => json!({"anyOf": inner.clone()}),
        })
        .collect();
    json!(variants)
}

/// Whether a cleaned `anyOf` variant admits null on its own: an
/// explicit `nullable: true` (the cleaned form of a null disjunct), a
/// `type: "null"` or null `enum` entry reached through a `$ref`, or a
/// nested `anyOf` with an admitting variant. An explicit
/// `nullable: false` rejects regardless of the rest.
fn variant_admits_null(variant: &Value, depth: usize) -> bool {
    let Some(fields) = variant.as_object() else { return false; };
    fields_admit_null(fields, depth)
}

fn fields_admit_null(fields: &serde_json::Map<String, Value>, depth: usize) -> bool {
    if fields.get("nullable") == Some(&json!(false)) {
        return false;
    }
    if fields.get("nullable") == Some(&json!(true))
        || fields.get("type").and_then(Value::as_str) == Some("null")
        || fields
            .get("enum")
            .and_then(Value::as_array)
            .is_some_and(|entries| entries.iter().any(Value::is_null))
    {
        return true;
    }
    depth < 64
        && fields
            .get("anyOf")
            .and_then(Value::as_array)
            .is_some_and(|variants| {
                variants.iter().any(|variant| variant_admits_null(variant, depth + 1))
            })
}

/// Whether a cleaned schema's composition rejects null: it carries an
/// `anyOf` list no variant of which admits null, and no
/// `nullable: true` disjunct marker of its own. Such a side conjoined
/// with a `nullable: true` side must win — the marker alone would
/// admit null past the composition.
fn composition_rejects_null(fields: &serde_json::Map<String, Value>) -> bool {
    fields.get("nullable") != Some(&json!(true))
        && fields
            .get("anyOf")
            .and_then(Value::as_array)
            .is_some_and(|variants| {
                !variants.iter().any(|variant| variant_admits_null(variant, 0))
            })
}

/// Merge two already-cleaned (already budget-charged) schemas that both
/// apply: `$ref` target plus its sibling keywords, an `allOf` branch
/// plus the node, or a singleton `anyOf`/`oneOf` plus its siblings.
/// The rule never widens past either side where the merged shape can
/// represent both: `required`/`propertyOrdering` union, `enum`
/// intersects, numeric bounds keep the stricter side, `nullable`
/// intersects, `anyOf` lists conjoin (see `conjoin_any_of`), nested
/// `properties`/`items` merge recursively, and `integer` narrows
/// `number`. A conflicting scalar constraint with no representable
/// intersection in one Gemini schema — a different `type`, `pattern`,
/// or `format` — keeps the base value instead of letting the overlay
/// erase it. Only annotations (`title`/`description`/`default`/
/// `example`) take the sibling's value. Set membership is hashed on
/// the serialized entry, and re-serializing the base list to build
/// that set is charged to the budget on every merge: the base list
/// was charged once when cleaned, but an `allOf` chain merges into
/// it repeatedly, so uncharged rehashing was quadratic in branch
/// count times list width. An unaffordable rehash exhausts the
/// budget and keeps the base list, like other truncation here.
fn merge_cleaned_schema(
    mut base: serde_json::Map<String, Value>,
    overlay: serde_json::Map<String, Value>,
    budget: &mut usize,
) -> serde_json::Map<String, Value> {
    fn entry_key(value: &Value) -> String {
        serde_json::to_string(value).unwrap_or_default()
    }
    // Null must be admitted by both sides. A `nullable: true` marker
    // is one side's null disjunct; conjoined with a side whose
    // `anyOf` admits no null it must not survive, or the merged
    // schema admits null past that composition. Precomputed from
    // both sides as given, so the outcome does not depend on which
    // of `nullable`/`anyOf` the overlay iterates first.
    // The null-rejection scan walks each side's `anyOf` variants
    // (and their `enum` lists); repeated merges into the same base
    // would rescan it uncharged, so the scan is charged by payload
    // like the rehash below. Unaffordable counts as rejecting
    // (narrowing) rather than admitting null past the composition.
    // A side with no `anyOf` cannot reject this way, so it is not
    // scanned or charged.
    let base_rejects_null = match base.get("anyOf") {
        Some(any_of) if charge_payload(any_of, budget) => composition_rejects_null(&base),
        Some(_) => true,
        None => false,
    };
    let overlay_rejects_null = match overlay.get("anyOf") {
        Some(any_of) if charge_payload(any_of, budget) => {
            composition_rejects_null(&overlay)
        }
        Some(_) => true,
        None => false,
    };
    for (key, value) in overlay {
        // A malformed sibling keyword must not erase a valid base
        // constraint: `"minimum": "x"` beside a `$ref` (or in a later
        // `allOf` branch) would otherwise replace the target's bound
        // with a value protobuf cannot take, widening the schema and
        // breaking the request. `default`/`example` accept any shape,
        // so they always take the overlay.
        let malformed_over_valid = match key.as_str() {
            "required" | "enum" | "propertyOrdering" | "anyOf" => {
                !value.is_array() && base.get(&key).is_some_and(Value::is_array)
            }
            "properties" | "items" => {
                !value.is_object() && base.get(&key).is_some_and(Value::is_object)
            }
            "type" | "description" | "title" | "pattern" | "format" => {
                !value.is_string() && base.get(&key).is_some_and(Value::is_string)
            }
            "nullable" => !value.is_boolean() && base.get(&key).is_some_and(Value::is_boolean),
            "minimum" | "maximum" | "minLength" | "maxLength" | "minItems" | "maxItems"
            | "minProperties" | "maxProperties" => {
                !value.is_number() && base.get(&key).is_some_and(Value::is_number)
            }
            _ => false,
        };
        if malformed_over_valid {
            continue;
        }
        match key.as_str() {
            // Both bounds apply: keep the stricter one, overlay-wins
            // would widen the schema past the base constraint.
            "minimum" | "minLength" | "minItems" | "minProperties" => {
                let stricter = match (base.get(&key).and_then(Value::as_f64), value.as_f64()) {
                    (Some(base_bound), Some(overlay_bound)) => base_bound > overlay_bound,
                    _ => false,
                };
                if !stricter {
                    base.insert(key, value);
                }
            }
            "maximum" | "maxLength" | "maxItems" | "maxProperties" => {
                let stricter = match (base.get(&key).and_then(Value::as_f64), value.as_f64()) {
                    (Some(base_bound), Some(overlay_bound)) => base_bound < overlay_bound,
                    _ => false,
                };
                if !stricter {
                    base.insert(key, value);
                }
            }
            // Null must be admitted by both sides: an overlay marker
            // does not land on a base composition that rejects null.
            "nullable" => {
                if !(value == json!(true)
                    && (base_rejects_null
                        || base.get("nullable") == Some(&json!(false))))
                {
                    base.insert(key, value);
                }
            }
            // Both lists apply: union, overlay-wins would drop the
            // base's required names (or its property ordering).
            "required" | "propertyOrdering" => {
                // Charge re-serializing the base list into the
                // seen set (see the fn doc); unaffordable keeps
                // the base list and exhausts the budget.
                if value.is_array()
                    && base.get(&key).is_some_and(Value::is_array)
                    && !charge_payload(base.get(&key).unwrap(), budget)
                {
                    continue;
                }
                match (base.get_mut(&key), value) {
                    (Some(Value::Array(required)), Value::Array(extra)) => {
                        let mut seen: std::collections::HashSet<String> =
                            required.iter().map(entry_key).collect();
                        for name in extra {
                            if seen.insert(entry_key(&name)) {
                                required.push(name);
                            }
                        }
                    }
                    (_, value) => {
                        base.insert(key, value);
                    }
                }
            }
            // Conflicting scalar constraints keep the base: overlay-
            // wins erased the target's `pattern`/`type`/`format`
            // outright. `integer` is the one representable narrowing
            // of a base `number`; the reverse keeps `integer`.
            "type" => {
                let narrow = match (
                    base.get("type").and_then(Value::as_str),
                    value.as_str(),
                ) {
                    (Some(base_type), Some(overlay_type)) => {
                        base_type.eq_ignore_ascii_case("number")
                            && overlay_type.eq_ignore_ascii_case("integer")
                    }
                    (None, _) => true,
                    _ => false,
                };
                if narrow {
                    base.insert(key, value);
                }
            }
            "pattern" | "format" => {
                if !base.get(&key).is_some_and(|existing| existing != &value) {
                    base.insert(key, value);
                }
            }
            // Both disjunctions apply: conjoin, never drop one. An
            // overlay composition that rejects null also clears a
            // base `nullable: true` marker (an explicit `false`
            // stays); the marker was the base side's null disjunct,
            // and this side does not admit it.
            "anyOf" => {
                if overlay_rejects_null
                    && base.get("nullable") == Some(&json!(true))
                {
                    base.remove("nullable");
                }
                match (base.remove("anyOf"), value) {
                    (Some(Value::Array(base_variants)), Value::Array(overlay_variants)) => {
                        let conjoined =
                            conjoin_any_of(base_variants, overlay_variants, budget);
                        base.insert(key, conjoined);
                    }
                    (_, value) => {
                        base.insert(key, value);
                    }
                }
            }
            "enum" => {
                // Charge re-serializing the base list into the
                // allowed set, as for `required` above.
                if value.is_array()
                    && base.get("enum").is_some_and(Value::is_array)
                    && !charge_payload(base.get("enum").unwrap(), budget)
                {
                    continue;
                }
                match (base.get("enum"), value) {
                    (Some(Value::Array(allowed)), Value::Array(extra)) => {
                        let allowed: std::collections::HashSet<String> =
                            allowed.iter().map(entry_key).collect();
                        let mut seen = std::collections::HashSet::new();
                        let kept: Vec<Value> = extra
                            .into_iter()
                            .filter(|entry| {
                                let key = entry_key(entry);
                                allowed.contains(&key) && seen.insert(key)
                            })
                            .collect();
                        base.insert(key, Value::Array(kept));
                    }
                    (_, value) => {
                        base.insert(key, value);
                    }
                }
            }
            "properties" => match (base.get_mut("properties"), value) {
                (Some(Value::Object(properties)), Value::Object(extra)) => {
                    for (name, schema) in extra {
                        match (properties.remove(&name), schema) {
                            (Some(Value::Object(base_prop)), Value::Object(overlay_prop)) => {
                                properties.insert(
                                    name,
                                    Value::Object(merge_cleaned_schema(
                                        base_prop,
                                        overlay_prop,
                                        budget,
                                    )),
                                );
                            }
                            (_, schema) => {
                                properties.insert(name, schema);
                            }
                        }
                    }
                }
                (_, value) => {
                    base.insert(key, value);
                }
            },
            "items" => match (base.remove("items"), value) {
                (Some(Value::Object(base_items)), Value::Object(overlay_items)) => {
                    base.insert(
                        key,
                        Value::Object(merge_cleaned_schema(base_items, overlay_items, budget)),
                    );
                }
                (_, value) => {
                    base.insert(key, value);
                }
            },
            _ => {
                base.insert(key, value);
            }
        }
    }
    base
}

/// Clean one schema node's own keywords (everything except a resolvable
/// `$ref`, which `clean_schema` merges this over). No array-`items`
/// defaulting here: that runs once on the merged result, so a sibling
/// `type: "array"` cannot stamp a placeholder `items` over the target's.
fn clean_schema_keywords(
    object: &serde_json::Map<String, Value>,
    root: &Value,
    depth: usize,
    budget: &mut usize,
) -> serde_json::Map<String, Value> {
    // Known keys are looked up directly, never by iterating the node:
    // junk-key width is attacker-controlled and this node is re-cleaned
    // per $ref expansion copy, so per-copy work must stay constant in
    // node width. Unsupported keywords ($schema, exclusiveMinimum,
    // ...) are simply never looked up and cannot reach protobuf.
    // Composition branches that all apply at once — `allOf` branches
    // and a singleton `anyOf`/`oneOf` — merge into `base`, and the
    // node's own keywords merge over them, exactly like `$ref`
    // siblings: extending then overwriting dropped a singleton's
    // `required`/`enum`/`properties` whenever a sibling repeated the
    // keyword, and `allOf` was never looked up at all, so its whole
    // constraint vanished. The fixed lookup order also fixes
    // precedence where key-order iteration was input-dependent: an
    // explicit `nullable` overwrites an inferred one, and `const`
    // overwrites a sibling `enum` (intersecting a branch `enum`).
    let mut base = serde_json::Map::new();
    let mut out = serde_json::Map::new();
    for key in ["anyOf", "oneOf"] {
        let Some(variants) = object.get(key).and_then(Value::as_array) else { continue; };
        let mut alternatives = Vec::new();
        let mut saw_null = false;
        for variant in variants {
            if *budget == 0 {
                break;
            }
            if variant.get("type").and_then(Value::as_str) == Some("null") {
                // Charge null variants: they emit no node, so uncharged
                // a wide null list would be re-scanned per copy.
                if charge_units(budget, 1) {
                    saw_null = true;
                }
            } else {
                alternatives.push(clean_schema(variant, root, depth + 1, budget));
            }
        }
        // Build this composition's own schema first, with its null
        // disjunct as a `nullable: true` marker on that schema, then
        // merge it into `base` as a conjunct. Stamping the marker
        // straight onto `base` let one composition's null widen past
        // another composition beside it (`anyOf: [null, ...]` beside
        // a `oneOf` with no null variant admitted null the `oneOf`
        // rejects); merging makes the marker survive only when every
        // applying side admits null. Merging (rather than writing
        // `out`) also conjoins a second multi-variant list with the
        // first instead of overwriting it in the single `anyOf` slot.
        let singleton = alternatives.len() == 1;
        let mut composition = if singleton {
            match alternatives.pop() {
                Some(Value::Object(fields)) => fields,
                _ => serde_json::Map::new(),
            }
        } else if !alternatives.is_empty() {
            let mut fields = serde_json::Map::new();
            fields.insert("anyOf".into(), json!(alternatives));
            fields
        } else {
            serde_json::Map::new()
        };
        if saw_null && composition.get("nullable") != Some(&json!(false)) {
            composition.insert("nullable".into(), json!(true));
        } else if singleton && !saw_null && !fields_admit_null(&composition, 0) {
            // A flattened singleton loses the `anyOf` list
            // `composition_rejects_null` keys on, so its rejection
            // of null would vanish in the merge: `anyOf: [null,
            // string]` beside `oneOf: [integer]` (or the reverse,
            // or either side reached through a `$ref`) kept the
            // `nullable: true` marker past the singleton. Stamp the
            // rejection explicitly; the merge's `nullable` arm then
            // blocks/clears a marker from the other side, in either
            // order. A singleton that admits null itself (marker,
            // null `enum` entry, nested admitting `anyOf`) is left
            // alone above.
            composition.insert("nullable".into(), json!(false));
        }
        if !composition.is_empty() {
            base = merge_cleaned_schema(base, composition, budget);
        }
    }
    if let Some(branches) = object.get("allOf").and_then(Value::as_array) {
        for branch in branches {
            if *budget == 0 || depth >= 32 {
                break;
            }
            if !branch.is_object() {
                // Boolean branch schemas emit no node here; charge
                // them so a wide list is not re-scanned per copy.
                if !charge_units(budget, 1) {
                    break;
                }
                continue;
            }
            if let Value::Object(fields) = clean_schema(branch, root, depth + 1, budget) {
                base = merge_cleaned_schema(base, fields, budget);
            }
        }
    }
    if let Some(value) = object.get("type") {
        if let Some(kinds) = value.as_array() {
            let mut kind = None;
            let mut nullable = false;
            for entry in kinds.iter().take(TYPE_ARRAY_SCAN_CAP) {
                match entry.as_str() {
                    Some("null") => nullable = true,
                    // A non-string entry (`type: [123]`) is malformed,
                    // not a kind: skip it instead of cloning it into
                    // the protobuf `type` field.
                    Some(_) if kind.is_none() => kind = Some(entry),
                    _ => {}
                }
            }
            if let Some(kind) = kind {
                if charge_payload(kind, budget) {
                    out.insert("type".into(), kind.clone());
                }
            }
            if nullable {
                out.insert("nullable".into(), json!(true));
            }
        } else if value.is_string() && charge_payload(value, budget) {
            out.insert("type".into(), value.clone());
        }
    }
    for key in [
        "description", "title", "enum", "nullable",
        "minimum", "maximum", "pattern", "required", "propertyOrdering",
        "format", "minLength", "maxLength", "minItems", "maxItems",
        "minProperties", "maxProperties", "default", "example",
    ] {
        let Some(value) = object.get(key) else { continue; };
        // A wrong-typed allowlisted value (`minimum: "x"`,
        // `required: "zip"`, `nullable: "yes"`) cloned verbatim
        // reaches protobuf in a shape it cannot take. Drop it; the
        // check is O(1), so dropping costs nothing per expansion
        // copy. `default`/`example` accept any shape and are exempt.
        let well_typed = match key {
            "description" | "title" | "pattern" | "format" => value.is_string(),
            "enum" | "required" | "propertyOrdering" => value.is_array(),
            "nullable" => value.is_boolean(),
            "minimum" | "maximum" => value.is_number(),
            "minLength" | "maxLength" | "minItems" | "maxItems" | "minProperties"
            | "maxProperties" => value.as_u64().is_some(),
            _ => true,
        };
        if well_typed && charge_payload(value, budget) {
            // Name lists keep only string entries, after charging
            // the whole payload so the filter walk stays bounded by
            // charged bytes.
            let value = if matches!(key, "required" | "propertyOrdering") {
                json!(value
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|entry| entry.is_string())
                    .cloned()
                    .collect::<Vec<_>>())
            } else {
                value.clone()
            };
            out.insert(key.into(), value);
        }
    }
    if let Some(properties) = object.get("properties").and_then(Value::as_object) {
        let mut emitted = serde_json::Map::new();
        for (name, value) in properties {
            if *budget == 0 || !charge_text(name, budget) {
                break;
            }
            emitted.insert(name.clone(), clean_schema(value, root, depth + 1, budget));
        }
        out.insert("properties".into(), Value::Object(emitted));
    }
    if let Some(value) = object.get("items") {
        // With the budget spent, `clean_schema` returns an uncharged
        // stub; merging it would stamp `type: "object"` over a branch
        // or `$ref` target `items`. Omit it instead: finalizing
        // stamps the placeholder only if the merged schema is an
        // array still lacking `items`.
        if *budget > 0 {
            out.insert("items".into(), clean_schema(value, root, depth + 1, budget));
        }
    }
    if let Some(value) = object.get("const") {
        if charge_payload(value, budget) {
            out.insert("enum".into(), json!([value]));
        }
    }
    merge_cleaned_schema(base, out, budget)
}

/// Gemini's `parameters` field is a protobuf Schema, not arbitrary JSON
/// Schema. Only visit schema nodes: tool argument names under `properties`
/// must never be mistaken for keywords (e.g. an argument named `$schema`).
///
/// Expansion is bounded by one shared budget, never reset per branch:
/// depth alone does not bound branching `$ref` (self-referencing
/// properties, `anyOf` variants, an acyclic `$defs` diamond). Every
/// emitted node/entry is charged, sibling lists truncate on exhaustion
/// instead of stubbing each remaining entry, cloned allowlisted
/// payload is charged by size, and per-node scans stay constant in
/// attacker-controlled width (known-key lookup, charged null
/// variants, capped `type` array scan). Truncation degrades schema
/// fidelity silently, like the depth limit, rather than failing the request.
pub fn sanitize_tool_schema(schema: &Value) -> Value {
    let mut budget = MAX_SCHEMA_UNITS;
    sanitize_tool_schema_with_budget(schema, &mut budget)
}

/// As `sanitize_tool_schema`, drawing from a caller-owned request-level
/// budget shared across declarations; a single schema still cannot take
/// more than `MAX_SCHEMA_UNITS` of it.
pub fn sanitize_tool_schema_with_budget(schema: &Value, budget: &mut usize) -> Value {
    let allowance = (*budget).min(MAX_SCHEMA_UNITS);
    let mut remaining = allowance;
    let out = clean_schema(schema, schema, 0, &mut remaining);
    *budget -= allowance - remaining;
    out
}

#[cfg(test)]
mod sanitize_tool_schema_tests {
    use super::{
        openai_request_to_gemini, sanitize_tool_schema, sanitize_tool_schema_with_budget,
        MAX_SCHEMA_UNITS,
    };
    use serde_json::{json, Value};

    fn count_objects(value: &Value) -> usize {
        match value {
            Value::Object(map) => {
                1 + map.values().map(count_objects).sum::<usize>()
            }
            Value::Array(items) => items.iter().map(count_objects).sum(),
            _ => 0,
        }
    }

    // 8192 charged units, each emitting at most one schema object plus
    // a properties map, stays well under this; the unbounded expansion
    // was tens of millions of nodes for the cases below.
    const BOUND: usize = 20_000;

    fn serialized_len(value: &Value) -> usize {
        serde_json::to_string(value).unwrap().len()
    }

    // Budget left after one schema: the work proxy for the width
    // tests below, where output was already small and only the
    // uncharged iteration was unbounded.
    fn budget_after(schema: &Value) -> (Value, usize) {
        let mut budget = MAX_SCHEMA_UNITS;
        let out = sanitize_tool_schema_with_budget(schema, &mut budget);
        (out, budget)
    }

    #[test]
    fn self_referencing_properties_are_bounded() {
        let schema = json!({"type": "object", "properties": {
            "p0": {"$ref": "#"}, "p1": {"$ref": "#"}, "p2": {"$ref": "#"}
        }});
        let out = sanitize_tool_schema(&schema);
        assert_eq!(out["type"], "object");
        assert!(
            count_objects(&out) <= BOUND,
            "output objects {} exceed bound",
            count_objects(&out)
        );
    }

    #[test]
    fn self_referencing_any_of_variants_are_bounded() {
        let schema = json!({"anyOf": [{"$ref": "#"}, {"$ref": "#"}, {"$ref": "#"}]});
        let out = sanitize_tool_schema(&schema);
        assert!(
            count_objects(&out) <= BOUND,
            "output objects {} exceed bound",
            count_objects(&out)
        );
    }

    #[test]
    fn acyclic_defs_diamond_is_bounded() {
        // d0 -> 2x d1 -> 2x d2 ... with no cycle at all: cycle
        // detection alone cannot bound this, the node budget must.
        let mut defs = serde_json::Map::new();
        for level in 0..20 {
            let next = format!("#/$defs/d{}", level + 1);
            defs.insert(
                format!("d{level}"),
                json!({"type": "object", "properties": {
                    "x": {"$ref": next.clone()}, "y": {"$ref": next}
                }}),
            );
        }
        defs.insert("d20".into(), json!({"type": "string"}));
        let schema = json!({
            "type": "object",
            "properties": {"a": {"$ref": "#/$defs/d0"}},
            "$defs": Value::Object(defs)
        });
        let out = sanitize_tool_schema(&schema);
        assert_eq!(out["type"], "object");
        assert!(
            count_objects(&out) <= BOUND,
            "output objects {} exceed bound",
            count_objects(&out)
        );
    }

    #[test]
    fn legitimate_nested_ref_schema_is_unchanged() {
        let schema = json!({
            "type": "object",
            "properties": {
                "home": {"$ref": "#/$defs/address"},
                "work": {"$ref": "#/$defs/address"},
                "tags": {"type": "array", "items": {"$ref": "#/$defs/label"}}
            },
            "required": ["home"],
            "$defs": {
                "address": {"type": "object", "properties": {
                    "city": {"type": "string"},
                    "zip": {"type": "string", "pattern": "^[0-9]{5}$"}
                }, "required": ["city"]},
                "label": {"type": "string", "enum": ["a", "b"]}
            }
        });
        let out = sanitize_tool_schema(&schema);
        assert!(out.get("$defs").is_none());
        assert_eq!(out["required"], json!(["home"]));
        for place in ["home", "work"] {
            assert_eq!(out["properties"][place]["type"], "object");
            assert_eq!(
                out["properties"][place]["properties"]["city"]["type"],
                "string"
            );
            assert_eq!(
                out["properties"][place]["properties"]["zip"]["pattern"],
                "^[0-9]{5}$"
            );
            assert_eq!(
                out["properties"][place]["required"],
                json!(["city"])
            );
        }
        assert_eq!(out["properties"]["tags"]["items"]["type"], "string");
        assert_eq!(
            out["properties"]["tags"]["items"]["enum"],
            json!(["a", "b"])
        );
    }
    #[test]
    fn ref_siblings_merge_over_target_instead_of_dropping() {
        // Keywords beside `$ref` apply alongside the target: a sibling
        // `required` unions with the target's, a sibling `enum`
        // intersects it, and a sibling `default` survives. Returning
        // the target alone dropped all three.
        let schema = json!({
            "type": "object",
            "properties": {
                "home": {"$ref": "#/$defs/address", "required": ["zip", "city"]},
                "label": {"$ref": "#/$defs/label", "enum": ["b", "c"], "default": "b"}
            },
            "$defs": {
                "address": {"type": "object", "properties": {
                    "city": {"type": "string"},
                    "zip": {"type": "string"}
                }, "required": ["city"]},
                "label": {"type": "string", "enum": ["a", "b"]}
            }
        });
        let out = sanitize_tool_schema(&schema);
        assert_eq!(
            out["properties"]["home"]["required"],
            json!(["city", "zip"])
        );
        assert_eq!(
            out["properties"]["home"]["properties"]["zip"]["type"],
            "string"
        );
        assert_eq!(out["properties"]["label"]["type"], "string");
        assert_eq!(out["properties"]["label"]["enum"], json!(["b"]));
        assert_eq!(out["properties"]["label"]["default"], "b");
        // A self-referencing sibling stays budget-bounded like a bare
        // self-reference: the overlay is charged per expansion copy.
        let schema = json!({"type": "object", "properties": {
            "p0": {"$ref": "#", "default": {}},
            "p1": {"$ref": "#", "default": {}},
            "p2": {"$ref": "#", "default": {}}
        }});
        let out = sanitize_tool_schema(&schema);
        assert!(count_objects(&out) <= BOUND, "objects {}", count_objects(&out));
    }

    #[test]
    fn composition_siblings_merge_instead_of_dropping() {
        // `allOf` branches and a singleton `anyOf` apply alongside the
        // node's own keywords, like `$ref` siblings: `allOf` was never
        // looked up (whole constraint dropped) and singleton fields
        // were overwritten by any sibling repeating the keyword.
        let out = sanitize_tool_schema(&json!({
            "allOf": [
                {"type": "object", "properties": {"city": {"type": "string"}},
                 "required": ["city"], "minProperties": 2},
                {"properties": {"zip": {"type": "string"}}, "required": ["zip"]}
            ],
            "properties": {"note": {"type": "string"}},
            "required": ["note"], "minProperties": 1
        }));
        assert_eq!(out["type"], "object");
        assert_eq!(out["required"], json!(["city", "zip", "note"]));
        assert_eq!(out["properties"]["city"]["type"], "string");
        assert_eq!(out["properties"]["zip"]["type"], "string");
        assert_eq!(out["properties"]["note"]["type"], "string");
        // Both bounds apply: the stricter one survives.
        assert_eq!(out["minProperties"], 2);

        let out = sanitize_tool_schema(&json!({
            "anyOf": [{"type": "string", "enum": ["a", "b"], "minLength": 3,
                       "nullable": false}],
            "enum": ["b", "c"], "minLength": 1, "nullable": true
        }));
        assert_eq!(out["type"], "string");
        assert_eq!(out["enum"], json!(["b"]));
        assert_eq!(out["minLength"], 3);
        assert_eq!(out["nullable"], false);

        // A malformed sibling list cannot erase the target's list.
        let out = sanitize_tool_schema(&json!({
            "$ref": "#/$defs/address", "required": "zip",
            "$defs": {"address": {"type": "object", "required": ["city"]}}
        }));
        assert_eq!(out["required"], json!(["city"]));

        // Same for other typed keywords: a malformed sibling bound,
        // `nullable`, or `pattern` cannot erase the target's valid
        // constraint (or reach protobuf in its place).
        let out = sanitize_tool_schema(&json!({
            "$ref": "#/$defs/code", "minimum": "x", "nullable": "yes",
            "pattern": 3, "type": 3,
            "$defs": {"code": {"type": "string", "minimum": 5,
                               "nullable": false, "pattern": "^a"}}
        }));
        assert_eq!(out["minimum"], 5);
        assert_eq!(out["nullable"], false);
        assert_eq!(out["pattern"], "^a");
        assert_eq!(out["type"], "string");

        // Self-referencing `allOf` stays budget-bounded: every branch
        // copy is charged like a `$ref` expansion.
        let schema = json!({"type": "object", "properties": {
            "p0": {"allOf": [{"$ref": "#"}]},
            "p1": {"allOf": [{"$ref": "#"}]},
            "p2": {"allOf": [{"$ref": "#"}]}
        }});
        let out = sanitize_tool_schema(&schema);
        assert!(count_objects(&out) <= BOUND, "objects {}", count_objects(&out));
    }

    #[test]
    fn wide_self_referencing_properties_truncate_instead_of_stubbing_each() {
        // Width is the multiplier the node-only budget missed: each of
        // the ~4096 root copies used to emit all 1000 children, mostly
        // as uncharged stubs (millions of objects from ~20 KB).
        let mut properties = serde_json::Map::new();
        for i in 0..1000 {
            properties.insert(format!("p{i}"), json!({"$ref": "#"}));
        }
        let schema = json!({"type": "object", "properties": Value::Object(properties)});
        let out = sanitize_tool_schema(&schema);
        assert!(count_objects(&out) <= BOUND, "objects {}", count_objects(&out));
        assert!(serialized_len(&out) <= 600_000, "bytes {}", serialized_len(&out));
    }

    #[test]
    fn wide_self_referencing_any_of_truncates_instead_of_stubbing_each() {
        let variants: Vec<Value> = (0..1000).map(|_| json!({"$ref": "#"})).collect();
        let schema = json!({"anyOf": variants});
        let out = sanitize_tool_schema(&schema);
        assert!(count_objects(&out) <= BOUND, "objects {}", count_objects(&out));
        assert!(serialized_len(&out) <= 600_000, "bytes {}", serialized_len(&out));
    }

    #[test]
    fn big_description_payload_is_charged_by_bytes() {
        // One 100 KB description on a self-referencing root was cloned
        // per expanded copy: ~410 MB from ~100 KB of input.
        let schema = json!({
            "type": "object",
            "description": "x".repeat(100_000),
            "properties": {"p0": {"$ref": "#"}, "p1": {"$ref": "#"}, "p2": {"$ref": "#"}}
        });
        let out = sanitize_tool_schema(&schema);
        assert!(serialized_len(&out) <= 300_000, "bytes {}", serialized_len(&out));
    }

    #[test]
    fn big_enum_payload_is_charged_by_bytes() {
        let values: Vec<Value> = (0..2000).map(|i| json!(format!("value-{i:04}-{}", "y".repeat(40)))).collect();
        let schema = json!({
            "type": "string",
            "enum": values,
            "properties": {"p0": {"$ref": "#"}, "p1": {"$ref": "#"}, "p2": {"$ref": "#"}}
        });
        let out = sanitize_tool_schema(&schema);
        assert!(serialized_len(&out) <= 300_000, "bytes {}", serialized_len(&out));
    }

    #[test]
    fn aggregate_tools_and_response_schema_share_one_budget() {
        // 1024 declarations each minting a fresh allowance was the
        // aggregate multiplier; names still survive, parameters stub
        // once the shared request budget is spent.
        let tools: Vec<Value> = (0..1024)
            .map(|i| json!({"type": "function", "function": {
                "name": format!("tool{i}"),
                "parameters": {"type": "object", "properties": {
                    "p0": {"$ref": "#"}, "p1": {"$ref": "#"}, "p2": {"$ref": "#"}
                }}
            }}))
            .collect();
        let body = json!({
            "messages": [{"role": "user", "content": "hi"}],
            "tools": tools,
            "response_format": {"type": "json_schema", "json_schema": {
                "name": "r",
                "schema": {"type": "object", "properties": {
                    "p0": {"$ref": "#"}, "p1": {"$ref": "#"}, "p2": {"$ref": "#"}
                }}
            }}
        });
        let out = openai_request_to_gemini(&body);
        let declarations = out["tools"][0]["functionDeclarations"].as_array().unwrap();
        assert_eq!(declarations.len(), 1024);
        assert_eq!(declarations[1023]["name"], "tool1023");
        assert!(count_objects(&out) <= 300_000, "objects {}", count_objects(&out));
        assert!(serialized_len(&out) <= 8_000_000, "bytes {}", serialized_len(&out));
    }

    #[test]
    fn legitimate_many_tools_are_preserved() {
        let tools: Vec<Value> = (0..50)
            .map(|i| {
                let mut properties = serde_json::Map::new();
                for j in 0..10 {
                    properties.insert(
                        format!("arg{j}"),
                        json!({"type": "string", "description": "d".repeat(80)}),
                    );
                }
                json!({"type": "function", "function": {
                    "name": format!("tool{i}"),
                    "description": "does a thing",
                    "parameters": {"type": "object", "properties": Value::Object(properties),
                                   "required": ["arg0"]}
                }})
            })
            .collect();
        let body = json!({"messages": [{"role": "user", "content": "hi"}], "tools": tools});
        let out = openai_request_to_gemini(&body);
        let declarations = out["tools"][0]["functionDeclarations"].as_array().unwrap();
        assert_eq!(declarations.len(), 50);
        let last = &declarations[49]["parameters"];
        assert_eq!(last["properties"].as_object().unwrap().len(), 10);
        assert_eq!(last["properties"]["arg9"]["description"], "d".repeat(80));
        assert_eq!(last["required"], json!(["arg0"]));
    }

    #[test]
    fn junk_keys_do_not_multiply_per_copy_work() {
        // 100k unsupported keys on a self-referencing node were
        // iterated and string-matched for every expanded copy
        // (~205M iterations here, billions at body-cap width).
        // Known-key lookup makes junk width change neither the
        // output nor the budget spent.
        let clean = json!({
            "description": "keep",
            "anyOf": [{"$ref": "#"}, {"$ref": "#"}]
        });
        let mut junk = serde_json::Map::new();
        for i in 0..100_000 {
            junk.insert(format!("j{i}"), json!(0));
        }
        junk.insert("description".into(), json!("keep"));
        junk.insert("anyOf".into(), json!([{"$ref": "#"}, {"$ref": "#"}]));
        let (clean_out, clean_budget) = budget_after(&clean);
        let (junk_out, junk_budget) = budget_after(&Value::Object(junk));
        assert!(junk_out == clean_out);
        assert_eq!(junk_budget, clean_budget);
        assert!(count_objects(&junk_out) <= BOUND, "objects {}", count_objects(&junk_out));
    }

    #[test]
    fn wide_null_any_of_variants_are_charged() {
        // Null variants emit no node, so uncharged they were walked
        // per expanded copy. Charged, they spend the schema budget
        // and truncate like any other sibling list.
        let mut variants: Vec<Value> =
            (0..100_000).map(|_| json!({"type": "null"})).collect();
        variants.push(json!({"$ref": "#"}));
        variants.push(json!({"$ref": "#"}));
        let (out, budget) = budget_after(&json!({"anyOf": variants}));
        assert_eq!(out, json!({"nullable": true}));
        assert_eq!(budget, 0);
        // The legitimate nullable shape is preserved.
        let out = sanitize_tool_schema(&json!({
            "anyOf": [{"type": "string"}, {"type": "null"}]
        }));
        assert_eq!(out["type"], "string");
        assert_eq!(out["nullable"], true);
    }

    #[test]
    fn wide_type_array_scan_is_capped() {
        // find/any walked the whole type array per expanded copy.
        // Past the scan cap, width changes neither output nor budget.
        let mut kinds: Vec<Value> = (0..100_000).map(|_| json!("null")).collect();
        kinds.push(json!("object"));
        let wide = json!({"type": kinds, "anyOf": [{"$ref": "#"}, {"$ref": "#"}]});
        let capped_kinds: Vec<Value> = (0..16).map(|_| json!("null")).collect();
        let capped = json!({"type": capped_kinds, "anyOf": [{"$ref": "#"}, {"$ref": "#"}]});
        let (wide_out, wide_budget) = budget_after(&wide);
        let (capped_out, capped_budget) = budget_after(&capped);
        assert!(wide_out == capped_out);
        assert_eq!(wide_budget, capped_budget);
        assert!(count_objects(&wide_out) <= BOUND, "objects {}", count_objects(&wide_out));
        // Legitimate unions, kind after some nulls included, survive.
        let out = sanitize_tool_schema(&json!({"type": ["null", "string"]}));
        assert_eq!(out["type"], "string");
        assert_eq!(out["nullable"], true);
        let mut kinds: Vec<Value> = (0..8).map(|_| json!("null")).collect();
        kinds.push(json!("integer"));
        let out = sanitize_tool_schema(&json!({"type": kinds}));
        assert_eq!(out["type"], "integer");
        assert_eq!(out["nullable"], true);
    }

    #[test]
    fn merge_rehash_of_wide_lists_is_charged() {
        // Merging re-serialized and re-hashed the whole base
        // `required`/`propertyOrdering`/`enum` list on every merge,
        // uncharged: one wide list (charged once) plus hundreds of
        // tiny allOf branches rehashed it per branch (~26.8M entry
        // serializations per schema at budget-optimal widths).
        // The rehash is charged like other repeated work, so the
        // budget exhausts and later branches truncate instead.
        for key in ["required", "propertyOrdering"] {
            let wide: Vec<Value> = (0..4096).map(|i| json!(format!("e{i}"))).collect();
            let mut branches = vec![json!({key: wide})];
            for _ in 0..512 {
                branches.push(json!({key: ["e0"]}));
            }
            let started = std::time::Instant::now();
            let (_out, budget) = budget_after(&json!({"allOf": branches}));
            eprintln!("wide {key} merge: {:?}, budget left {budget}", started.elapsed());
            assert_eq!(budget, 0, "{key} merge rehash must exhaust the budget");
        }
        // `enum` intersects, so the first merge shrinks the wide
        // base to the shared entry and later rehashes are cheap:
        // the one wide rehash is charged (budget drops), but it
        // does not exhaust, and the result is exact.
        let wide: Vec<Value> = (0..4096).map(|i| json!(format!("e{i}"))).collect();
        let mut branches = vec![json!({"enum": wide})];
        for _ in 0..512 {
            branches.push(json!({"enum": ["e0"]}));
        }
        let (out, budget) = budget_after(&json!({"allOf": branches}));
        assert_eq!(out["enum"], json!(["e0"]));
        assert!(budget < MAX_SCHEMA_UNITS, "enum rehash must be charged, left {budget}");
        // Legitimate small merges still union/intersect exactly.
        let out = sanitize_tool_schema(&json!({"allOf": [
            {"required": ["a"], "enum": ["x", "y"]},
            {"required": ["b"], "enum": ["y", "z"]}
        ]}));
        assert_eq!(out["required"], json!(["a", "b"]));
        assert_eq!(out["enum"], json!(["y"]));
    }

    #[test]
    fn fixed_key_precedence_is_input_order_independent() {
        // Known-key lookup replaces key-order iteration, so these
        // precedences no longer depend on input key order.
        for schema in [
            json!({"enum": ["a"], "const": "b"}),
            json!({"const": "b", "enum": ["a"]}),
        ] {
            assert_eq!(sanitize_tool_schema(&schema)["enum"], json!(["b"]));
        }
        for schema in [
            json!({"title": "sibling", "type": "object",
                   "anyOf": [{"type": "string", "title": "variant"}]}),
            json!({"anyOf": [{"type": "string", "title": "variant"}],
                   "type": "object", "title": "sibling"}),
        ] {
            let out = sanitize_tool_schema(&schema);
            assert_eq!(out["title"], "sibling");
            // A conflicting sibling `type` no longer erases the
            // variant's: the merge keeps the base constraint.
            assert_eq!(out["type"], "string");
        }
        let out = sanitize_tool_schema(&json!({
            "type": ["string", "null"], "nullable": false
        }));
        assert_eq!(out["type"], "string");
        assert_eq!(out["nullable"], false);
    }

    #[test]
    fn any_of_beside_one_of_conjoins_instead_of_dropping_one() {
        // Both multi-variant: the second list used to overwrite the
        // first in the single `anyOf` slot. The oneOf variants carry
        // long descriptions, so the cheaper conjunction nests the
        // anyOf list inside each oneOf variant; either direction
        // must preserve every variant of both sides.
        let out = sanitize_tool_schema(&json!({
            "anyOf": [
                {"type": "string", "pattern": "^a"},
                {"type": "string", "pattern": "^b"}
            ],
            "oneOf": [
                {"minLength": 3, "description": "d".repeat(200)},
                {"maxLength": 5, "description": "d".repeat(200)}
            ]
        }));
        let outer = out["anyOf"].as_array().unwrap();
        assert_eq!(outer.len(), 2);
        assert_eq!(outer[0]["minLength"], 3);
        assert_eq!(outer[1]["maxLength"], 5);
        for variant in outer {
            let inner = variant["anyOf"].as_array().unwrap();
            assert_eq!(inner.len(), 2);
            assert_eq!(inner[0]["pattern"], "^a");
            assert_eq!(inner[1]["pattern"], "^b");
        }

        // Same conjunction through the merge path: a `$ref` target's
        // `anyOf` beside a sibling `anyOf` keeps both lists.
        let out = sanitize_tool_schema(&json!({
            "$ref": "#/$defs/code",
            "anyOf": [{"minLength": 3}, {"maxLength": 5}],
            "$defs": {"code": {"anyOf": [
                {"type": "string", "pattern": "^a"},
                {"type": "string", "pattern": "^b"}
            ]}}
        }));
        let serialized = serde_json::to_string(&out).unwrap();
        for needle in ["^a", "^b", "minLength", "maxLength"] {
            assert!(serialized.contains(needle), "{needle} dropped: {serialized}");
        }
    }

    #[test]
    fn null_variant_in_one_composition_does_not_widen_past_another() {
        // A null variant cleans to a `nullable: true` marker. When a
        // second composition beside it admits no null, the marker
        // must not survive the conjunction: `anyOf: [null, ...]`
        // beside a null-free `oneOf` used to admit the null the
        // `oneOf` rejects.
        let out = sanitize_tool_schema(&json!({
            "anyOf": [
                {"type": "null"},
                {"type": "string", "pattern": "^a"},
                {"type": "string", "pattern": "^b"}
            ],
            "oneOf": [{"type": "integer"}, {"type": "boolean"}]
        }));
        assert_ne!(out.get("nullable"), Some(&json!(true)), "{out}");
        let serialized = serde_json::to_string(&out).unwrap();
        for needle in ["^a", "^b", "integer", "boolean"] {
            assert!(serialized.contains(needle), "{needle} dropped: {serialized}");
        }

        // Same widening through a `$ref`: the target's null disjunct
        // beside a sibling `anyOf` with no null variant.
        let out = sanitize_tool_schema(&json!({
            "$ref": "#/$defs/code",
            "anyOf": [{"type": "integer"}, {"type": "boolean"}],
            "$defs": {"code": {"anyOf": [
                {"type": "null"}, {"type": "string"}
            ]}}
        }));
        assert_ne!(out.get("nullable"), Some(&json!(true)), "{out}");
        let serialized = serde_json::to_string(&out).unwrap();
        for needle in ["string", "integer", "boolean"] {
            assert!(serialized.contains(needle), "{needle} dropped: {serialized}");
        }

        // Reverse order (null-free side first, marker second) and
        // the `allOf` route reject null the same way.
        let out = sanitize_tool_schema(&json!({
            "anyOf": [{"type": "integer"}, {"type": "boolean"}],
            "oneOf": [
                {"type": "null"},
                {"type": "string", "pattern": "^a"},
                {"type": "string", "pattern": "^b"}
            ]
        }));
        assert_ne!(out.get("nullable"), Some(&json!(true)), "{out}");
        let out = sanitize_tool_schema(&json!({
            "anyOf": [
                {"type": "null"},
                {"type": "string", "pattern": "^a"},
                {"type": "string", "pattern": "^b"}
            ],
            "allOf": [{"anyOf": [{"type": "integer"}, {"type": "boolean"}]}]
        }));
        assert_ne!(out.get("nullable"), Some(&json!(true)), "{out}");

        // A null-free singleton composition flattens to its lone
        // variant, losing the `anyOf` list the rejection check keys
        // on: the other side's marker survived in both orders.
        let out = sanitize_tool_schema(&json!({
            "anyOf": [{"type": "null"}, {"type": "string"}],
            "oneOf": [{"type": "integer"}]
        }));
        assert_ne!(out.get("nullable"), Some(&json!(true)), "{out}");
        let out = sanitize_tool_schema(&json!({
            "anyOf": [{"type": "integer"}],
            "oneOf": [
                {"type": "null"}, {"type": "string"}, {"type": "boolean"}
            ]
        }));
        assert_ne!(out.get("nullable"), Some(&json!(true)), "{out}");
        let serialized = serde_json::to_string(&out).unwrap();
        for needle in ["integer", "string", "boolean"] {
            assert!(serialized.contains(needle), "{needle} dropped: {serialized}");
        }

        // Same singleton widening through a `$ref`, in both orders:
        // null-free singleton target beside a null-admitting
        // sibling, and null-admitting target beside a null-free
        // singleton sibling (multi-variant marker side included).
        for schema in [
            json!({
                "$ref": "#/$defs/code",
                "anyOf": [{"type": "null"}, {"type": "string"}],
                "$defs": {"code": {"oneOf": [{"type": "integer"}]}}
            }),
            json!({
                "$ref": "#/$defs/code",
                "oneOf": [{"type": "integer"}],
                "$defs": {"code": {"anyOf": [
                    {"type": "null"}, {"type": "string"}
                ]}}
            }),
            json!({
                "$ref": "#/$defs/code",
                "oneOf": [
                    {"type": "null"}, {"type": "string"},
                    {"type": "boolean"}
                ],
                "$defs": {"code": {"anyOf": [{"type": "integer"}]}}
            }),
            json!({
                "$ref": "#/$defs/code",
                "anyOf": [{"type": "integer"}],
                "$defs": {"code": {"oneOf": [
                    {"type": "null"}, {"type": "string"},
                    {"type": "boolean"}
                ]}}
            }),
        ] {
            let out = sanitize_tool_schema(&schema);
            assert_ne!(out.get("nullable"), Some(&json!(true)), "{out}");
        }

        // A singleton that admits null itself keeps admitting it:
        // the rejection stamp must not overwrite its own marker or
        // null `enum` entry, alone or beside another admitting side.
        let out = sanitize_tool_schema(&json!({
            "anyOf": [{"type": ["string", "null"]}]
        }));
        assert_eq!(out["nullable"], true, "{out}");
        let out = sanitize_tool_schema(&json!({
            "anyOf": [{"enum": [null, "a"]}]
        }));
        assert_ne!(out.get("nullable"), Some(&json!(false)), "{out}");
        let out = sanitize_tool_schema(&json!({
            "anyOf": [{"type": "null"}, {"type": "string"}],
            "oneOf": [{"type": ["integer", "null"]}]
        }));
        assert_eq!(out["nullable"], true, "{out}");

        // Null admitted by every applying side stays nullable, and a
        // lone composition's null disjunct beside a nested `anyOf`
        // alternative is still a disjunct, not a conjunct.
        let out = sanitize_tool_schema(&json!({
            "anyOf": [
                {"type": "null"},
                {"type": "string", "pattern": "^a"},
                {"type": "string", "pattern": "^b"}
            ],
            "oneOf": [
                {"type": "null"}, {"type": "integer"}, {"type": "boolean"}
            ]
        }));
        assert_eq!(out["nullable"], true, "{out}");
        let out = sanitize_tool_schema(&json!({
            "$ref": "#/$defs/code",
            "anyOf": [
                {"type": "null"}, {"type": "integer"}, {"type": "boolean"}
            ],
            "$defs": {"code": {"anyOf": [
                {"type": "null"}, {"type": "string"}
            ]}}
        }));
        assert_eq!(out["nullable"], true, "{out}");
        let out = sanitize_tool_schema(&json!({
            "anyOf": [
                {"type": "null"},
                {"anyOf": [{"type": "integer"}, {"type": "boolean"}]}
            ]
        }));
        assert_eq!(out["nullable"], true, "{out}");
    }

    #[test]
    fn merge_conflicting_scalar_constraints_keep_base() {
        // Overlay-wins dropped the base `pattern`/conflicting
        // `type`/`format`: a sibling (or later `allOf` branch)
        // repeating them erased the target's constraint.
        let out = sanitize_tool_schema(&json!({
            "$ref": "#/$defs/code",
            "type": "integer", "pattern": "^b", "format": "email",
            "$defs": {"code": {"type": "string", "pattern": "^a",
                               "format": "date"}}
        }));
        assert_eq!(out["type"], "string");
        assert_eq!(out["pattern"], "^a");
        assert_eq!(out["format"], "date");

        let out = sanitize_tool_schema(&json!({
            "allOf": [
                {"type": "string", "pattern": "^a"},
                {"type": "integer", "pattern": "^b"}
            ]
        }));
        assert_eq!(out["type"], "string");
        assert_eq!(out["pattern"], "^a");

        // `integer` narrows `number` in either order; annotations
        // still take the sibling's value.
        for schema in [
            json!({"allOf": [{"type": "number"}], "type": "integer",
                   "title": "sibling"}),
            json!({"allOf": [{"type": "integer", "title": "branch"}],
                   "type": "number", "title": "sibling"}),
        ] {
            let out = sanitize_tool_schema(&schema);
            assert_eq!(out["type"], "integer");
            assert_eq!(out["title"], "sibling");
        }
    }

    #[test]
    fn standalone_malformed_allowlisted_keywords_are_dropped() {
        // No valid base to protect here: wrong-typed allowlisted
        // values were cloned verbatim into the protobuf schema.
        // `default`/`example` accept any shape and survive.
        let out = sanitize_tool_schema(&json!({
            "type": 3, "minimum": "x", "maximum": "x",
            "required": "zip", "propertyOrdering": "zip",
            "nullable": "yes", "pattern": 3, "format": 3,
            "description": 3, "title": 3, "enum": "a",
            "minLength": "3", "maxLength": 1.5, "minItems": -1,
            "default": {"any": 1}, "example": [1]
        }));
        for key in [
            "type", "minimum", "maximum", "required", "propertyOrdering",
            "nullable", "pattern", "format", "description", "title",
            "enum", "minLength", "maxLength", "minItems",
        ] {
            assert!(out.get(key).is_none(), "{key} kept: {out}");
        }
        assert_eq!(out["default"], json!({"any": 1}));
        assert_eq!(out["example"], json!([1]));

        // A non-string `type` array entry is not a kind; a later
        // string entry still counts, and name lists keep only
        // string entries.
        let out = sanitize_tool_schema(&json!({"type": [123]}));
        assert!(out.get("type").is_none(), "{out}");
        let out = sanitize_tool_schema(&json!({
            "type": [123, "string", "null"],
            "required": ["zip", 3], "propertyOrdering": ["zip", 3]
        }));
        assert_eq!(out["type"], "string");
        assert_eq!(out["nullable"], true);
        assert_eq!(out["required"], json!(["zip"]));
        assert_eq!(out["propertyOrdering"], json!(["zip"]));

        // Well-typed values are unchanged, nested included.
        let out = sanitize_tool_schema(&json!({
            "type": "object",
            "properties": {"n": {"type": "number", "minimum": 5,
                                 "nullable": false}}
        }));
        assert_eq!(out["properties"]["n"]["minimum"], 5);
        assert_eq!(out["properties"]["n"]["nullable"], false);
    }

}


pub fn openai_request_to_gemini(body: &Value) -> Value {
    let mut contents: Vec<Value> = Vec::new();
    let mut system_text: Vec<String> = Vec::new();

    if let Some(arr) = body.get("messages").and_then(|m| m.as_array()) {
        // Gemini matches a `functionResponse` to its `functionDeclarations` by
        // the *tool name*. A `tool_call_id` is an OpenAI-side handle the model
        // has never seen, so a response that carried it could not be paired
        // with anything and the agent loop broke on this lane. Pre-scan the
        // assistant turns for id → tool name, then answer by name.
        let mut call_name: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for msg in arr {
            if msg.get("role").and_then(|r| r.as_str()) != Some("assistant") {
                continue;
            }
            let Some(tcs) = msg.get("tool_calls").and_then(|t| t.as_array()) else {
                continue;
            };
            for tc in tcs {
                let (Some(id), Some(name)) = (
                    tc.get("id").and_then(|v| v.as_str()),
                    tc.pointer("/function/name").and_then(|v| v.as_str()),
                ) else {
                    continue;
                };
                call_name.insert(id.to_string(), name.to_string());
            }
        }

        for msg in arr {
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("user");
            match role {
                "system" | "developer" => {
                    let text = crate::translate::openai_claude::flatten_content(
                        &msg["content"],
                    );
                    if !text.is_empty() {
                        let both = arr.iter().any(|m| {
                            m.get("role").and_then(Value::as_str) == Some("system")
                        }) && arr.iter().any(|m| {
                            m.get("role").and_then(Value::as_str) == Some("developer")
                        });
                        if both && role == "developer" {
                            system_text.push(format!("[developer]\n{text}"));
                        } else {
                            system_text.push(text);
                        }
                    }
                }
                "assistant" => {
                    let mut parts: Vec<Value> = Vec::new();
                    if let Some(reasoning) = msg
                        .get("reasoning_content")
                        .or_else(|| msg.get("reasoning"))
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                    {
                        parts.push(json!({"text": reasoning, "thought": true}));
                    }
                    if let Some(name) = msg.get("name").and_then(Value::as_str).filter(|v| !v.is_empty()) {
                        parts.push(json!({"text": format!("[{name}]")}));
                    }
                    match msg.get("content") {
                        Some(Value::String(s)) if !s.is_empty() => parts.push(json!({"text": s})),
                        Some(Value::Array(pieces)) => {
                            for p in pieces {
                                if p.get("type").and_then(|t| t.as_str()) == Some("text") {
                                    parts.push(json!({"text": p["text"].clone()}));
                                }
                            }
                        }
                        _ => {}
                    }
                    if let Some(tcs) = msg.get("tool_calls").and_then(|t| t.as_array()) {
                        for tc in tcs {
                            let f = tc.get("function").cloned().unwrap_or(json!({}));
                            parts.push(json!({"functionCall": {"name": f.get("name").cloned().unwrap_or(json!("")), "args": tool_arguments_object(f.get("arguments"))}}));
                        }
                    }
                    // Legacy single `function_call` (pre-tool_calls clients).
                    if let Some(fc) = msg.get("function_call") {
                        parts.push(json!({"functionCall": {
                            "name": fc.get("name").cloned().unwrap_or(json!("")),
                            "args": tool_arguments_object(fc.get("arguments")),
                        }}));
                    }
                    contents.push(json!({"role": "model", "parts": parts}));
                }
                "tool" | "function" => {
                    // The name the *model* declared, not the id it never saw.
                    let name = msg
                        .get("tool_call_id")
                        .and_then(|v| v.as_str())
                        .and_then(|id| call_name.get(id).cloned())
                        .map(Value::String)
                        .or_else(|| msg.get("name").cloned())
                        .unwrap_or_else(|| msg.get("tool_call_id").cloned().unwrap_or(json!("")));
                    contents.push(json!({
                        "role": "user",
                        "parts": [{"functionResponse": {"name": name, "response": {"result": msg.get("content").cloned().unwrap_or(json!(""))}}}]
                    }));
                }
                _ => {
                    match msg.get("content") {
                        Some(Value::String(s)) => {
                            let text = match msg.get("name").and_then(Value::as_str).filter(|v| !v.is_empty()) {
                                Some(name) => format!("[{name}] {s}"),
                                None => s.clone(),
                            };
                            contents.push(json!({"role": "user", "parts": [{"text": text}]}))
                        }
                        Some(Value::Array(pieces)) => {
                            let mut parts: Vec<Value> = Vec::new();
                            for p in pieces {
                                let t = p.get("type").and_then(|x| x.as_str()).unwrap_or("text");
                                match t {
                                    "text" | "input_text" | "output_text" => parts.push(json!({"text": p.get("text").cloned().unwrap_or(json!(""))})),
                                    "input_image" => {
                                        // Responses spelling: image_url is a
                                        // bare string on the part itself.
                                        let wrapped = json!({"image_url": {"url": p.get("image_url").cloned().unwrap_or(json!(""))}});
                                        if let Some(part) = openai_image_to_gemini_part(&wrapped) {
                                            parts.push(part);
                                        }
                                    }
                                    "image_url" => {
                                        if let Some(part) = openai_image_to_gemini_part(p) {
                                            parts.push(part);
                                        }
                                    }
                                    "file" | "input_file" => {
                                        if let Some(part) = openai_file_to_gemini_part(p) {
                                            parts.push(part);
                                        }
                                    }
                                    // video/audio are first-class Gemini inlineData;
                                    // without these arms they were silently dropped.
                                    "video_url" | "input_video" => {
                                        if let Some(part) = crate::translate::helpers::video_part_to_gemini(p) {
                                            parts.push(part);
                                        }
                                    }
                                    "input_audio" | "audio" => {
                                        if let Some(part) = crate::translate::helpers::audio_part_to_gemini(p) {
                                            parts.push(part);
                                        }
                                    }
                                    "audio_url" => {
                                        if let Some(part) = crate::translate::helpers::audio_url_part_to_gemini(p) {
                                            parts.push(part);
                                        }
                                    }
                                    // Parity with convertOpenAIContentToParts: unknown
                                    // carriers still get one chance — Gemini-native
                                    // inline_data, a Claude base64 source, or a raw
                                    // data string — instead of being dropped.
                                    _ => {
                                        if let Some(part) = crate::translate::helpers::gemini_inline_passthrough(p)
                                            .or_else(|| crate::translate::helpers::claude_source_to_inline(p))
                                            .or_else(|| crate::translate::helpers::raw_data_string_to_inline(p, "application/pdf"))
                                        {
                                            parts.push(part);
                                        }
                                    }
                                }
                            }
                            contents.push(json!({"role": "user", "parts": parts}));
                        }
                        other => contents.push(json!({"role": "user", "parts": [{"text": other.cloned().unwrap_or(json!(""))}]})),
                    }
                }
            }
        }
    }

    // Gemini rejects a content with empty `parts`, and multi-turn requests
    // must alternate user/model: consecutive tool results (one OpenAI `tool`
    // message each) or back-to-back user turns otherwise 400. Drop empty
    // turns and merge same-role neighbours, concatenating parts — several
    // functionResponse parts in one user content is the documented shape.
    let mut merged: Vec<Value> = Vec::new();
    for content in contents {
        let parts = content
            .get("parts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if parts.is_empty() {
            continue;
        }
        let role = content.get("role").cloned().unwrap_or(json!("user"));
        if let Some(last) = merged.last_mut() {
            if last.get("role") == Some(&role) {
                if let Some(last_parts) =
                    last.get_mut("parts").and_then(Value::as_array_mut)
                {
                    last_parts.extend(parts);
                    continue;
                }
            }
        }
        merged.push(json!({"role": role, "parts": parts}));
    }
    let mut out = json!({"contents": merged});
    if !system_text.is_empty() {
        out["systemInstruction"] = json!({"parts": [{"text": system_text.join("\n")}]});
    }
    // Tool declarations: without them the model is offered no tools at all and
    // the request silently degrades to plain chat — the agent gets no
    // function calls back. The gateway normalizes the tools array before any
    // dialect translation, so each entry is the nested `{type, function}`
    // shape; a flat entry is accepted too.
    // One budget for every declaration plus responseSchema below: a
    // per-tool allowance would multiply by the declaration count.
    let mut schema_budget = MAX_REQUEST_SCHEMA_UNITS;
    if let Some(tools) = body.get("tools").and_then(|t| t.as_array()) {
        // An `allowed_tools` subset prunes the declarations too, so an
        // excluded tool is unreachable even on lanes that later
        // rewrite toolConfig (Antigravity VALIDATED) or only honour
        // allowedFunctionNames under ANY.
        let allowed = allowed_tools(body);
        let allowed_set: Option<std::collections::HashSet<&AllowedTool>> =
            allowed.as_ref().map(|entries| entries.iter().collect());
        let mut declarations: Vec<Value> = Vec::new();
        for tool in tools {
            let f = tool.get("function").unwrap_or(tool);
            // Canonical custom tools nest the name under
            // `custom.name`; disagreeing spellings name nothing.
            let name = offered_tool_name(tool).unwrap_or("");
            if name.is_empty()
                || allowed_set
                    .as_ref()
                    .is_some_and(|entries| !allowed_tool_kept(entries, tool))
            {
                continue;
            }
            let mut decl = json!({"name": name});
            if let Some(d) = f.get("description") {
                decl["description"] = d.clone();
            }
            if let Some(p) = f.get("parameters").or_else(|| f.get("input_schema")) {
                decl["parameters"] = sanitize_tool_schema_with_budget(p, &mut schema_budget);
            }
            declarations.push(decl);
        }
        if !declarations.is_empty() {
            out["tools"] = json!([{"functionDeclarations": declarations}]);
            out["toolConfig"] = json!({"functionCallingConfig": gemini_tool_mode(body)});
        } else if allowed.is_some() {
            // The subset named nothing offered: keep the restriction
            // visible (NONE, or ANY naming the subset for the
            // upstream to judge) instead of silently degrading to
            // unrestricted plain chat.
            out["toolConfig"] = json!({"functionCallingConfig": gemini_tool_mode(body)});
        }
    }
    let mut cfg = json!({});
    if let Some(t) = clamped_param(body.get("temperature"), 0.0, 2.0) {
        cfg["temperature"] = t;
    }
    if let Some(tp) = clamped_param(body.get("top_p"), 0.0, 1.0) {
        cfg["topP"] = tp;
    }
    if let Some(k) = body.get("top_k").and_then(Value::as_i64).filter(|k| *k > 0) {
        cfg["topK"] = json!(k);
    }
    if let Some(seed) = body.get("seed").and_then(Value::as_i64) {
        cfg["seed"] = json!(seed);
    }
    if let Some(n) = body.get("n").and_then(Value::as_i64).filter(|n| *n > 1) {
        cfg["candidateCount"] = json!(n);
    }
    if body.get("logprobs").and_then(Value::as_bool) == Some(true)
        || body.get("top_logprobs").is_some()
    {
        cfg["responseLogprobs"] = json!(true);
        if let Some(k) = body.get("top_logprobs").and_then(Value::as_i64) {
            cfg["logprobs"] = json!(k.clamp(0, 20));
        }
    }
    // Gemini generationConfig carries both penalties natively; they were
    // dropped, so a client tuning repetition got default behaviour.
    if let Some(p) = clamped_param(body.get("presence_penalty"), -2.0, 2.0) {
        cfg["presencePenalty"] = p;
    }
    if let Some(p) = clamped_param(body.get("frequency_penalty"), -2.0, 2.0) {
        cfg["frequencyPenalty"] = p;
    }
    // JSON mode: without this a `response_format` client got free-form
    // prose (often fenced) and its JSON parser failed downstream.
    if let Some(format) = body.get("response_format") {
        match format.get("type").and_then(Value::as_str) {
            Some("json_object") => {
                cfg["responseMimeType"] = json!("application/json");
            }
            Some("json_schema") => {
                cfg["responseMimeType"] = json!("application/json");
                if let Some(schema) = format.pointer("/json_schema/schema") {
                    cfg["responseSchema"] = sanitize_tool_schema_with_budget(schema, &mut schema_budget);
                }
            }
            _ => {}
        }
    }
    // F5: read all spellings (max_output_tokens is the Responses name and
    // arrives here via replayed bodies), only emit when the client actually
    // asked, and clamp to the endpoint/model ceiling.
    if let Some(req) = body
        .get("max_tokens")
        .or_else(|| body.get("max_completion_tokens"))
        .or_else(|| body.get("max_output_tokens"))
    {
        if crate::translate::helpers::is_positive_cap(req) {
            // adjust_max_tokens does not read max_output_tokens; normalise
            // the spelling first so an explicit cap is honoured, not
            // replaced by the 64000 default.
            let mut cap_body = body.clone();
            if cap_body.get("max_tokens").is_none()
                && cap_body.get("max_completion_tokens").is_none()
            {
                cap_body["max_tokens"] = req.clone();
            }
            let mt = crate::translate::helpers::adjust_max_tokens(
                &cap_body,
                crate::translate::helpers::MaxTokensOptions {
                    honor_explicit_cap: true,
                },
            );
            let ceiling = crate::translate::helpers::endpoint_max_output_cap(
                body.get("provider").and_then(Value::as_str).unwrap_or(""),
                body.get("model").and_then(Value::as_str).unwrap_or(""),
            );
            cfg["maxOutputTokens"] = json!(ceiling.map_or(mt, |c| mt.min(c)));
        }
    }
    if let Some(stop) = body.get("stop") {
        // Gemini accepts at most 5 stop sequences and rejects empty ones.
        let seqs: Vec<Value> = match stop {
            Value::String(s) if !s.is_empty() => vec![json!(s)],
            Value::Array(a) => a
                .iter()
                .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                .take(5)
                .cloned()
                .collect(),
            _ => Vec::new(),
        };
        if !seqs.is_empty() {
            cfg["stopSequences"] = Value::Array(seqs);
        }
    }
    let effort_none = body
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("none"))
        || body
            .pointer("/reasoning/effort")
            .and_then(Value::as_str)
            .is_some_and(|e| e.eq_ignore_ascii_case("none"))
        || body.pointer("/reasoning/enabled").and_then(Value::as_bool) == Some(false);
    if effort_none {
        // thinkingBudget 0 disables thinking where the model allows it
        // (Flash); Pro models reject 0, so omit the config there instead
        // of turning "no reasoning" into a 400. Previously "none" fell
        // through to a 1024 budget and switched reasoning on.
        let model = body.get("model").and_then(Value::as_str).unwrap_or("");
        if !model.to_ascii_lowercase().contains("pro") {
            cfg["thinkingConfig"] = json!({"thinkingBudget": 0});
        }
    } else if let Some(reasoning) = body.get("reasoning") {
        if reasoning
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
        {
            let mut thinking = json!({});
            if let Some(budget) = reasoning
                .get("max_tokens")
                .or_else(|| body.get("reasoning_budget"))
            {
                thinking["thinkingBudget"] = budget.clone();
            } else if let Some(effort) = reasoning.get("effort").and_then(Value::as_str) {
                thinking["thinkingBudget"] =
                    json!(crate::translate::openai_claude::reasoning_budget_for_effort(effort));
            }
            cfg["thinkingConfig"] = thinking;
        }
    } else if body.get("reasoning_effort").is_some() {
        let budget = body
            .get("reasoning_budget")
            .cloned()
            .or_else(|| {
                body.get("reasoning_effort")
                    .and_then(Value::as_str)
                    .map(|e| json!(crate::translate::openai_claude::reasoning_budget_for_effort(e)))
            })
            .unwrap_or(json!(1024));
        cfg["thinkingConfig"] = json!({"thinkingBudget": budget});
    }
    if cfg.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
        out["generationConfig"] = cfg;
    }
    out
}

/// Gemini `usageMetadata` → OpenAI usage. Thinking tokens
/// (`thoughtsTokenCount`) are billed output but are not in
/// `candidatesTokenCount`; omitting them undercounts completion and the
/// total. Cached prompt tokens surface as `prompt_tokens_details`.
fn gemini_usage_to_openai(u: &Value) -> Value {
    let prompt = u
        .get("promptTokenCount")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let candidates = u
        .get("candidatesTokenCount")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let thoughts = u
        .get("thoughtsTokenCount")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let completion = candidates.saturating_add(thoughts);
    let total = u
        .get("totalTokenCount")
        .and_then(Value::as_i64)
        .map(|t| t.max(0))
        .unwrap_or_else(|| prompt.saturating_add(completion));
    let mut usage = json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": total,
    });
    if let Some(cached) = u
        .get("cachedContentTokenCount")
        .and_then(Value::as_i64)
        .filter(|c| *c > 0)
    {
        usage["prompt_tokens_details"] = json!({"cached_tokens": cached});
    }
    if thoughts > 0 {
        usage["completion_tokens_details"] = json!({"reasoning_tokens": thoughts});
    }
    usage
}

// ---------- response: gemini (JSON) → openai (JSON) ----------

pub fn gemini_response_to_openai(g: &Value, model: &str) -> Value {
    let blocked = g
        .pointer("/promptFeedback/blockReason")
        .and_then(Value::as_str)
        .is_some_and(|r| !r.is_empty() && r != "BLOCK_REASON_UNSPECIFIED");
    let candidates = g
        .get("candidates")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    // Every candidate becomes a choice: n>1 (candidateCount) used to
    // return only candidate 0 with a 200, silently dropping the rest.
    let mut choices: Vec<Value> = Vec::new();
    for (index, cand) in candidates.iter().enumerate() {
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut tool_calls: Vec<Value> = Vec::new();
        let mut media_parts: Vec<Value> = Vec::new();
        if let Some(parts) = cand.pointer("/content/parts").and_then(|p| p.as_array()) {
            for part in parts {
                if let Some(t) = part.get("text").and_then(|t| t.as_str()) {
                    if part.get("thought").and_then(Value::as_bool) == Some(true) {
                        reasoning.push_str(t);
                    } else {
                        text.push_str(t);
                    }
                }
                if let Some(media) = crate::translate::helpers::gemini_media_to_openai(part) {
                    media_parts.push(media);
                }
                if let Some(fc) = part.get("functionCall") {
                    tool_calls.push(json!({
                        "id": fc.get("id").cloned().filter(|v| v.as_str().is_some_and(|x| !x.is_empty()))
                            .unwrap_or_else(|| json!(format!("call_{}", uuid::Uuid::new_v4().simple()))),
                        "type": "function",
                        "function": {
                            "name": fc.get("name").cloned().unwrap_or(json!("")),
                            "arguments": fc.get("args").cloned().unwrap_or(json!({})).to_string(),
                        }
                    }));
                }
            }
        }
        let has_tool_calls = !tool_calls.is_empty();
        let mut message = json!({"role": "assistant"});
        if media_parts.is_empty() {
            if !text.is_empty() {
                message["content"] = Value::String(text);
            } else if has_tool_calls {
                message["content"] = Value::Null;
            }
        } else {
            let mut blocks: Vec<Value> = Vec::new();
            if !text.is_empty() {
                blocks.push(json!({"type": "text", "text": text}));
            }
            blocks.extend(media_parts);
            message["content"] = Value::Array(blocks);
        }
        if has_tool_calls {
            message["tool_calls"] = Value::Array(tool_calls);
        }
        if !reasoning.is_empty() {
            message["reasoning_content"] = json!(reasoning);
        }
        let finish = if has_tool_calls
            && cand.get("finishReason").and_then(Value::as_str) == Some("STOP")
        {
            "tool_calls"
        } else {
            map_gemini_finish(
                cand.get("finishReason")
                    .and_then(|f| f.as_str())
                    .unwrap_or("STOP"),
            )
        };
        if let Some(grounding) = cand.get("groundingMetadata") {
            message["annotations"] = json!([{"type": "grounding", "grounding": grounding}]);
        }
        if let Some(citations) = cand.get("citationMetadata") {
            message["citations"] = citations.clone();
        }
        let mut choice = json!({"index": index, "message": message, "finish_reason": finish});
        if let Some(fr) = cand.get("finishReason").and_then(Value::as_str) {
            if matches!(fr, "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL") {
                choice["upstream_finish_reason"] = json!(fr);
                if let Some(msg) = cand.get("finishMessage").and_then(Value::as_str) {
                    choice["upstream_finish_message"] = json!(msg);
                }
            }
        }
        if let Some(lp) = cand.get("avgLogprobs") {
            choice["logprobs"] = json!({"content": [], "avg_logprobs": lp});
        }
        choices.push(choice);
    }
    if choices.is_empty() {
        choices.push(json!({
            "index": 0,
            "message": {"role": "assistant", "content": ""},
            "finish_reason": if blocked { "content_filter" } else { "stop" }
        }));
    }
    let usage = g.get("usageMetadata").cloned().unwrap_or(json!({}));
    json!({
        "id": format!("chatcmpl-gemini-{}", g.get("responseId").and_then(|r| r.as_str()).unwrap_or("0")),
        "object": "chat.completion",
        "created": crate::translate::responses::now_unix(),
        "model": model,
        "choices": choices,
        "usage": gemini_usage_to_openai(&usage)
    })
}

pub fn map_gemini_finish(fr: &str) -> &'static str {
    match fr {
        "STOP" => "stop",
        "MAX_TOKENS" => "length",
        "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII"
        | "IMAGE_SAFETY" | "IMAGE_PROHIBITED_CONTENT" | "IMAGE_RECITATION" => {
            "content_filter"
        }
        // A malformed/unexpected tool call is a model error, not a
        // policy refusal: content_filter would tell clients (and the
        // refusal/cooldown logic) the request was blocked. OpenAI's
        // finish vocabulary has no error value, so this maps to stop
        // and callers preserve the upstream reason alongside it.
        "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL" => "stop",
        // OTHER/UNSPECIFIED and any novel upstream reason are not safety
        // verdicts: mapping them to content_filter invented a refusal
        // for a benign stop (same rule as the Claude/OpenAI mapping).
        _ => "stop",
    }
}

// ---------- streaming: gemini SSE data → openai chunk values ----------

#[derive(Default, Debug)]
pub struct GeminiStreamState {
    pub role_sent: bool,
    pub tool_count: i64,
    pub finish: Option<String>,
    pub usage: Option<Value>,
    /// Candidate indices whose finish chunk already went downstream:
    /// an upstream repeating finishReason per chunk must not emit a
    /// `stop` finish after every chunk.
    pub finished_indices: Vec<usize>,
}

/// Convert one gemini streaming payload into openai chat chunk values.
pub fn gemini_stream_to_openai_chunks(
    data: &Value,
    model: &str,
    chunk_id: &str,
    created: i64,
    state: &mut GeminiStreamState,
) -> Vec<Value> {
    let mut chunks = Vec::new();
    if let Some(u) = data.get("usageMetadata") {
        state.usage = Some(gemini_usage_to_openai(u));
    }
    // A blocked prompt streams back with no candidates, only
    // promptFeedback: surface it as a content_filter finish instead of an
    // empty stream the pump then reports as a failed turn.
    let blocked = data
        .pointer("/promptFeedback/blockReason")
        .and_then(Value::as_str)
        .is_some_and(|r| !r.is_empty() && r != "BLOCK_REASON_UNSPECIFIED");
    let cands = data
        .get("candidates")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    if cands.is_empty() && blocked && state.finish.is_none() {
        state.finish = Some("content_filter".to_string());
        let mut chunk = openai_chunk(
            chunk_id,
            created,
            model,
            json!({}),
            Some("content_filter".to_string()),
        );
        if let Some(u) = &state.usage {
            chunk["usage"] = u.clone();
        }
        chunks.push(chunk);
        return chunks;
    }
    for (cand_index, cand) in cands.iter().enumerate() {
        // A candidate can carry finishReason with no content at all
        // (SAFETY/MAX_TOKENS before any part); skipping it lost the finish.
        let parts = cand
            .pointer("/content/parts")
            .and_then(|p| p.as_array())
            .cloned()
            .unwrap_or_default();
        for part in &parts {
            let text = part.get("text").and_then(|t| t.as_str()).unwrap_or("");
            if !text.is_empty() {
                let mut delta = json!({});
                if !state.role_sent {
                    delta["role"] = json!("assistant");
                    state.role_sent = true;
                }
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    delta["reasoning_content"] = json!(text);
                } else {
                    delta["content"] = json!(text);
                }
                chunks.push(openai_chunk_indexed(chunk_id, created, model, cand_index, delta, None));
            }
            if let Some(media) = crate::translate::helpers::gemini_media_to_openai(part) {
                let mut delta = json!({"content": [media]});
                if !state.role_sent {
                    delta["role"] = json!("assistant");
                    state.role_sent = true;
                }
                chunks.push(openai_chunk_indexed(chunk_id, created, model, cand_index, delta, None));
            }
            if let Some(fc) = part.get("functionCall") {
                let mut delta = json!({});
                delta["tool_calls"] = json!([{
                    "index": state.tool_count,
                    "id": fc.get("id").cloned().filter(|v| v.as_str().is_some_and(|x| !x.is_empty()))
                        .unwrap_or_else(|| json!(format!("call_{}", uuid::Uuid::new_v4().simple()))),
                    "type": "function",
                    "function": {
                        "name": fc.get("name").cloned().unwrap_or(json!("")),
                        "arguments": fc.get("args").cloned().unwrap_or(json!({})).to_string(),
                    }
                }]);
                state.tool_count += 1;
                chunks.push(openai_chunk_indexed(chunk_id, created, model, cand_index, delta, None));
            }
        }
        if let Some(fr) = cand
            .get("finishReason")
            .and_then(|f| f.as_str())
            .filter(|_| !state.finished_indices.contains(&cand_index))
        {
            state.finished_indices.push(cand_index);
            // Gemini says STOP for tool-call turns too.
            let finish = if fr == "STOP" && state.tool_count > 0 {
                "tool_calls"
            } else {
                map_gemini_finish(fr)
            };
            state.finish = Some(finish.to_string());
            // The finish (and usage) used to be recorded in state and then
            // never emitted: OpenAI clients saw [DONE] with no
            // finish_reason chunk and no usage at all on this lane.
            let mut chunk = openai_chunk_indexed(
                chunk_id,
                created,
                model,
                cand_index,
                json!({}),
                Some(finish.to_string()),
            );
            if let Some(u) = &state.usage {
                chunk["usage"] = u.clone();
            }
            if let Some(grounding) = cand.get("groundingMetadata") {
                chunk["choices"][0]["delta"]["annotations"] =
                    json!([{"type": "grounding", "grounding": grounding}]);
            }
            if matches!(fr, "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL") {
                chunk["choices"][0]["upstream_finish_reason"] = json!(fr);
            }
            chunks.push(chunk);
        }
    }
    chunks
}

pub fn openai_chunk(
    chunk_id: &str,
    created: i64,
    model: &str,
    delta: Value,
    finish: Option<String>,
) -> Value {
    openai_chunk_indexed(chunk_id, created, model, 0, delta, finish)
}

pub fn openai_chunk_indexed(
    chunk_id: &str,
    created: i64,
    model: &str,
    index: usize,
    delta: Value,
    finish: Option<String>,
) -> Value {
    json!({
        "id": chunk_id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{"index": index, "delta": delta, "finish_reason": finish.map(Value::from).unwrap_or(Value::Null)}]
    })
}

#[cfg(test)]
mod tool_declarations_tests {
    use super::openai_request_to_gemini;
    use serde_json::json;

    /// D5: a request that carries tools must produce `functionDeclarations`
    /// on the Gemini wire, otherwise the model is offered no tools at all.
    #[test]
    fn tools_are_translated_into_function_declarations() {
        let body = json!({
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "bash",
                    "description": "run a command",
                    "parameters": {"type": "object", "properties": {"command": {"type": "string"}}}
                }
            }]
        });
        let out = openai_request_to_gemini(&body);
        let decls = &out["tools"][0]["functionDeclarations"];
        assert_eq!(decls[0]["name"], "bash");
        assert_eq!(decls[0]["description"], "run a command");
        assert_eq!(decls[0]["parameters"]["type"], "object");
        assert_eq!(
            out["toolConfig"]["functionCallingConfig"]["mode"], "AUTO",
            "the model must be free to answer without a tool"
        );
    }

    /// A flat (unwrapped) tool is accepted as well.
    #[test]
    fn a_flat_tool_is_accepted() {
        let body = json!({
            "messages": [],
            "tools": [{"name": "read", "input_schema": {"type": "object"}}]
        });
        let out = openai_request_to_gemini(&body);
        assert_eq!(out["tools"][0]["functionDeclarations"][0]["name"], "read");
        assert_eq!(
            out["tools"][0]["functionDeclarations"][0]["parameters"]["type"],
            "object"
        );
    }

    /// R-C1: a `functionResponse` must carry the *tool name* the model
    /// declared, not the `tool_call_id` it has never seen — otherwise Gemini
    /// cannot pair the result with its `functionDeclarations` and the agent
    /// loop breaks on this lane.
    #[test]
    fn tool_responses_carry_the_tool_name_not_the_call_id() {
        let body = json!({
            "messages": [
                {"role": "user", "content": "run a command"},
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "call_1", "type": "function",
                     "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "file.txt"}
            ],
            "tools": [{"type": "function", "function": {"name": "bash", "parameters": {"type": "object"}}}]
        });
        let out = openai_request_to_gemini(&body);
        // contents = [user, assistant, tool] → the response is the third entry
        let resp = &out["contents"][2]["parts"][0]["functionResponse"];
        assert_eq!(
            resp["name"], "bash",
            "the response must name the tool, got {:?}",
            resp["name"]
        );
        // and the functionCall the model saw carried the same name
        assert_eq!(
            out["contents"][1]["parts"][0]["functionCall"]["name"],
            "bash"
        );
    }

    /// A response whose call id is unknown (a replayed transcript, say) falls
    /// back to the id rather than emitting nothing.
    #[test]
    fn an_unknown_call_id_falls_back_to_the_id() {
        let body = json!({
            "messages": [
                {"role": "tool", "tool_call_id": "orphan_1", "content": "x"}
            ]
        });
        let out = openai_request_to_gemini(&body);
        assert_eq!(
            out["contents"][0]["parts"][0]["functionResponse"]["name"],
            "orphan_1"
        );
    }

    /// A body without tools must not gain a tools key.
    #[test]
    fn no_tools_means_no_declarations() {
        let out = openai_request_to_gemini(&json!({"messages": []}));
        assert!(out.get("tools").is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn openai_to_gemini_request() {
        let oai = json!({
            "model": "gemini-2.5-flash",
            "max_tokens": 100,
            "temperature": 0.5,
            "messages": [
                {"role": "system", "content": "Sys"},
                {"role": "user", "content": "Hi"},
                {"role": "assistant", "content": "Hello"},
                {"role": "user", "content": "Bye"}
            ]
        });
        let g = openai_request_to_gemini(&oai);
        assert_eq!(g["systemInstruction"]["parts"][0]["text"], "Sys");
        let cs = g["contents"].as_array().unwrap();
        assert_eq!(cs[0]["role"], "user");
        assert_eq!(cs[0]["parts"][0]["text"], "Hi");
        assert_eq!(cs[1]["role"], "model");
        assert_eq!(cs[2]["role"], "user");
        assert_eq!(g["generationConfig"]["maxOutputTokens"], 100);
        assert_eq!(g["generationConfig"]["temperature"], 0.5);
    }

    #[test]
    fn image_parts_mapped_for_gemini() {
        let oai = json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "look"},
                {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,SEk="}},
                {"type": "image_url", "image_url": {"url": "https://cdn.example/i.png"}}
            ]}]
        });
        let g = openai_request_to_gemini(&oai);
        let parts = g["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts[0]["text"], "look");
        assert_eq!(parts[1]["inlineData"]["mimeType"], "image/jpeg");
        assert_eq!(parts[1]["inlineData"]["data"], "SEk=");
        assert_eq!(parts[2]["fileData"]["fileUri"], "https://cdn.example/i.png");
    }

    #[test]
    fn video_and_audio_parts_reach_gemini_instead_of_dropping() {
        let g = openai_request_to_gemini(&json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "watch"},
                {"type": "video_url", "video_url": {"url": "https://cdn.example/clip.mp4"}},
                {"type": "input_audio", "input_audio": {"data": "AUQ=", "format": "mp3"}},
                {"type": "audio_url", "audio_url": {"url": "data:audio/wav;base64,V0FY"}}
            ]}]
        }));
        let parts = g["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 4, "no media part may be dropped: {parts:?}");
        assert_eq!(
            parts[1]["fileData"]["fileUri"],
            "https://cdn.example/clip.mp4"
        );
        assert_eq!(parts[1]["fileData"]["mimeType"], "video/mp4");
        assert_eq!(parts[2]["inlineData"]["mimeType"], "audio/mpeg");
        assert_eq!(parts[2]["inlineData"]["data"], "AUQ=");
        assert_eq!(parts[3]["inlineData"]["mimeType"], "audio/wav");
        assert_eq!(parts[3]["inlineData"]["data"], "V0FY");
    }

    #[test]
    fn unknown_carrier_falls_back_to_claude_source_or_inline_data() {
        let g = openai_request_to_gemini(&json!({
            "model": "gemini-2.5-pro",
            "messages": [{"role": "user", "content": [
                {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERi0="}},
                {"type": "weird", "inline_data": {"mime_type": "image/png", "data": "data:image/png;base64,UE5H"}}
            ]}]
        }));
        let parts = g["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2, "fallback chain lost a part: {parts:?}");
        assert_eq!(parts[0]["inlineData"]["mimeType"], "application/pdf");
        assert_eq!(parts[0]["inlineData"]["data"], "JVBERi0=");
        assert_eq!(parts[1]["inlineData"]["data"], "UE5H");
    }

    #[test]
    fn gemini_inline_parts_translate_back_to_openai_media() {
        let g = json!({
            "candidates": [{"content": {"role": "model", "parts": [
                {"text": "made this"},
                {"inlineData": {"mimeType": "image/png", "data": "UE5H"}}
            ]}, "finishReason": "STOP"}]
        });
        let o = gemini_response_to_openai(&g, "gemini-2.5-flash");
        let content = o["choices"][0]["message"]["content"].as_array().unwrap();
        let media = content
            .iter()
            .find(|p| p["type"] == "image_url")
            .expect("image part");
        assert_eq!(media["image_url"]["url"], "data:image/png;base64,UE5H");
    }

    #[test]
    fn pdf_file_part_maps_to_gemini_inline_data() {
        let g = openai_request_to_gemini(&json!({
            "model": "gemini-2.5-pro",
            "messages": [{"role": "user", "content": [
                {"type": "file", "file": {"file_data": "data:application/pdf;base64,JVBERi0="}}
            ]}]
        }));
        assert_eq!(
            g["contents"][0]["parts"][0]["inlineData"]["mimeType"],
            "application/pdf"
        );
        assert_eq!(
            g["contents"][0]["parts"][0]["inlineData"]["data"],
            "JVBERi0="
        );
    }

    #[test]
    fn gemini_json_to_openai() {
        let g = json!({
            "candidates": [{
                "content": {"parts": [{"text": "hey"}, {"functionCall": {"name": "f", "args": {"a": 1}}}]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {"promptTokenCount": 4, "candidatesTokenCount": 9}
        });
        let oai = gemini_response_to_openai(&g, "gemini-2.5-flash");
        assert_eq!(oai["choices"][0]["message"]["content"], "hey");
        assert_eq!(
            oai["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
            "f"
        );
        // Gemini says STOP for tool-call turns; OpenAI clients dispatch on
        // finish_reason "tool_calls".
        assert_eq!(oai["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(oai["usage"]["prompt_tokens"], 4);
        assert_eq!(oai["usage"]["completion_tokens"], 9);
    }

    #[test]
    fn gemini_stream_to_chunks() {
        let mut st = GeminiStreamState::default();
        let d1 = json!({"candidates": [{"content": {"parts": [{"text": "he"}], "role": "model"}}]});
        let c1 = gemini_stream_to_openai_chunks(&d1, "m", "id1", 0, &mut st);
        assert_eq!(c1.len(), 1);
        assert_eq!(c1[0]["choices"][0]["delta"]["role"], "assistant");
        assert_eq!(c1[0]["choices"][0]["delta"]["content"], "he");

        let d2 = json!({"candidates": [{"content": {"parts": [{"text": "y"}]}, "finishReason": "MAX_TOKENS"}],
                         "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 8}});
        let c2 = gemini_stream_to_openai_chunks(&d2, "m", "id1", 0, &mut st);
        assert_eq!(c2[0]["choices"][0]["delta"]["content"], "y");
        assert_eq!(st.finish.as_deref(), Some("length"));
        assert_eq!(st.usage.as_ref().unwrap()["prompt_tokens"], 3);
    }

    #[test]
    fn finish_mapping() {
        assert_eq!(map_gemini_finish("STOP"), "stop");
        assert_eq!(map_gemini_finish("MAX_TOKENS"), "length");
        assert_eq!(map_gemini_finish("SAFETY"), "content_filter");
        assert_eq!(map_gemini_finish("MALFORMED_FUNCTION_CALL"), "stop");
        assert_eq!(map_gemini_finish("UNEXPECTED_TOOL_CALL"), "stop");
        assert_eq!(map_gemini_finish("OTHER"), "stop");
        // An unrecognised finish reason must not claim a clean stop.
        assert_eq!(map_gemini_finish("WEIRD"), "stop");
    }
}

#[cfg(test)]
mod tool_choice_mapping_tests {
    use super::openai_request_to_gemini;
    use serde_json::json;

    /// N5b: the lane used to hardcode AUTO, so a client asking for no tools
    /// was handed the whole toolset, and a required tool was optional.
    #[test]
    fn tool_choice_is_honoured() {
        for (choice, mode) in [
            (json!("none"), "NONE"),
            (json!("required"), "ANY"),
            (json!("auto"), "AUTO"),
        ] {
            let body = json!({
                "messages": [],
                "tool_choice": choice,
                "tools": [{"function": {"name": "bash", "parameters": {"type": "object"}}}]
            });
            let out = openai_request_to_gemini(&body);
            let got = out["toolConfig"]["functionCallingConfig"]["mode"]
                .as_str()
                .unwrap();
            assert_eq!(got, mode, "for tool_choice {choice}");
        }
    }

    #[test]
    fn a_forced_tool_names_the_target() {
        let body = json!({
            "messages": [],
            "tool_choice": {"type": "function", "function": {"name": "bash"}},
            "tools": [{"function": {"name": "bash", "parameters": {"type": "object"}}}]
        });
        let out = openai_request_to_gemini(&body);
        let cfg = &out["toolConfig"]["functionCallingConfig"];
        assert_eq!(cfg["mode"], "ANY");
        assert_eq!(cfg["allowedFunctionNames"][0], "bash");
    }

    /// No tool_choice at all keeps the default.
    #[test]
    fn absent_tool_choice_stays_auto() {
        let body = json!({"messages": [], "tools": [{"function": {"name": "bash"}}]});
        let out = openai_request_to_gemini(&body);
        assert_eq!(
            out["toolConfig"]["functionCallingConfig"]["mode"], "AUTO",
            "an absent tool_choice must not change the default"
        );
    }

    /// allowed_tools subset x mode matrix: declarations are pruned to
    /// the subset, mode:auto is VALIDATED+names (may answer; Gemini
    /// rejects allowedFunctionNames under AUTO), required is ANY,
    /// and a nameless subset fails closed as NONE — never ANY over
    /// the full toolset.
    #[test]
    fn allowed_tools_prunes_and_honours_mode() {
        let offered = json!([
            {"function": {"name": "read"}},
            {"function": {"name": "search"}},
            {"function": {"name": "delete"}}
        ]);
        for (subset, mode, want_decls, want_mode) in [
            (json!([{"type": "function", "name": "read"}]), "auto",
             vec!["read"], "VALIDATED"),
            (json!([{"type": "function", "name": "read"}]), "required",
             vec!["read"], "ANY"),
            (json!([{"type": "function", "name": "read"},
                    {"type": "function", "function": {"name": "search"}}]), "auto",
             vec!["read", "search"], "VALIDATED"),
            (json!([{"type": "function", "name": "read"},
                    {"type": "function", "name": "search"}]), "required",
             vec!["read", "search"], "ANY"),
            // Blank flat name must not shadow the nested name.
            (json!([{"type": "function", "name": " ",
                     "function": {"name": "read"}}]), "auto",
             vec!["read"], "VALIDATED"),
            (json!([{"type": "function"}]), "auto", vec![], "NONE"),
            (json!([{"type": "function"}]), "required", vec![], "NONE"),
            (json!([]), "required", vec![], "NONE"),
        ] {
            let out = openai_request_to_gemini(&json!({
                "messages": [], "tools": offered,
                "tool_choice": {"type": "allowed_tools", "mode": mode, "tools": subset}
            }));
            let decls: Vec<&str> = out["tools"][0]["functionDeclarations"].as_array()
                .map(|a| a.iter().filter_map(|d| d["name"].as_str()).collect())
                .unwrap_or_default();
            assert_eq!(decls, want_decls, "subset {subset} mode {mode}");
            assert!(!decls.contains(&"delete"), "excluded tool declared: {out}");
            let cfg = &out["toolConfig"]["functionCallingConfig"];
            assert_eq!(cfg["mode"], want_mode, "subset {subset} mode {mode}");
            if !want_decls.is_empty() {
                assert_eq!(cfg["allowedFunctionNames"], json!(want_decls),
                           "subset {subset} mode {mode}");
            }
            assert_ne!(cfg["mode"], "AUTO",
                       "AUTO+allowedFunctionNames is rejected upstream: {out}");
        }
        // Missing mode reads as auto: VALIDATED+names, never AUTO+names.
        let out = openai_request_to_gemini(&json!({
            "messages": [], "tools": offered,
            "tool_choice": {"type": "allowed_tools",
                            "tools": [{"type": "function", "name": "read"}]}
        }));
        let cfg = &out["toolConfig"]["functionCallingConfig"];
        assert_eq!(cfg["mode"], "VALIDATED", "{out}");
        assert_eq!(cfg["allowedFunctionNames"], json!(["read"]));
    }

    /// Subset-entry name spellings: a server entry named only via
    /// `function.name` names that one server tool (declaration and
    /// `allowedFunctionNames` alike), not every tool of its type;
    /// an entry whose spellings disagree names nothing.
    #[test]
    fn allowed_tools_subset_entry_name_spellings() {
        let offered = json!([
            {"type": "web_search", "name": "search"},
            {"type": "web_search", "name": "other"},
            {"function": {"name": "read"}},
            {"function": {"name": "delete"}}
        ]);
        let out = openai_request_to_gemini(&json!({
            "messages": [], "tools": offered,
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                "tools": [{"type": "web_search",
                           "function": {"name": "other"}}]}
        }));
        let decls: Vec<&str> = out["tools"][0]["functionDeclarations"].as_array()
            .map(|a| a.iter().filter_map(|d| d["name"].as_str()).collect())
            .unwrap_or_default();
        assert_eq!(decls, vec!["other"], "{out}");
        assert_eq!(
            out["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"],
            json!(["other"]), "{out}");

        for subset_entry in [
            json!({"type": "function", "name": "read",
                   "function": {"name": "delete"}}),
            json!({"type": "web_search", "name": "search",
                   "function": {"name": "other"}}),
            json!({"name": "read", "custom": {"name": "delete"}}),
        ] {
            let out = openai_request_to_gemini(&json!({
                "messages": [], "tools": offered,
                "tool_choice": {"type": "allowed_tools", "mode": "required",
                                "tools": [subset_entry]}
            }));
            assert!(out.get("tools").is_none(), "{out}");
            assert_eq!(
                out["toolConfig"]["functionCallingConfig"]["mode"], "NONE",
                "{out}");
        }
    }

    /// Kind collisions must not widen: a subset entry naming one kind
    /// never keeps a same-named declaration of another kind, a
    /// type-only server entry keeps the server tool it identifies
    /// (and names its declaration), and a blank flat name never
    /// shadows a server type.
    #[test]
    fn allowed_tools_kind_collision_does_not_widen() {
        let server = json!({"type": "web_search_20250305", "name": "web_search"});
        let function = json!({"type": "function",
                              "function": {"name": "web_search"}});
        let custom = json!({"type": "custom", "name": "read"});
        let read_fn = json!({"type": "function", "function": {"name": "read"}});
        for (offered, subset, mode, want_decls, want_mode, want_names) in [
            // Function subset, only the server tool offered.
            (vec![server.clone()],
             json!([{"type": "function", "name": "web_search"}]), "required",
             vec![], "ANY", Some(vec!["web_search"])),
            // Server subset, only the function offered.
            (vec![function.clone()],
             json!([{"type": "web_search_20250305", "name": "web_search"}]),
             "required", vec![], "ANY", Some(vec!["web_search"])),
            // Server subset with a mismatched name keeps nothing.
            (vec![server.clone()],
             json!([{"type": "web_search_20250305", "name": "other"}]),
             "required", vec![], "ANY", Some(vec!["other"])),
            // Server subset, exact type+name keeps it.
            (vec![server.clone()],
             json!([{"type": "web_search_20250305", "name": "web_search"}]),
             "required", vec!["web_search"], "ANY", Some(vec!["web_search"])),
            // Type-only server entry keeps the server tool and names
            // its declaration, under VALIDATED for mode:auto too.
            (vec![server.clone()],
             json!([{"type": "web_search_20250305"}]),
             "auto", vec!["web_search"], "VALIDATED", Some(vec!["web_search"])),
            // Type-only server entry, only a same-named function
            // offered: nothing kept, no name to list.
            (vec![function],
             json!([{"type": "web_search_20250305"}]),
             "required", vec![], "ANY", None),
            // Function subset must not keep a same-named custom tool,
            // and a custom subset must not keep the function.
            (vec![custom.clone()],
             json!([{"type": "function", "name": "read"}]), "required",
             vec![], "ANY", Some(vec!["read"])),
            (vec![read_fn.clone()],
             json!([{"type": "custom", "name": "read"}]), "required",
             vec![], "ANY", Some(vec!["read"])),
            (vec![custom.clone()],
             json!([{"type": "custom", "name": "read"}]), "required",
             vec!["read"], "ANY", Some(vec!["read"])),
            // Name-only entry matches function/custom by name, never
            // a server tool.
            (vec![custom], json!([{"name": "read"}]), "required",
             vec!["read"], "ANY", Some(vec!["read"])),
            (vec![server.clone()], json!([{"name": "web_search"}]), "required",
             vec![], "ANY", Some(vec!["web_search"])),
            // Server-typed hybrid carrying a function container is
            // still a server tool: a function entry must not keep it.
            (
                vec![json!({"type": "web_search_20250305", "name": "web_search",
                         "function": {"name": "web_search"}})],
                json!([{"type": "function", "name": "web_search"}]),
                "required",
                vec![],
                "ANY",
                Some(vec!["web_search"]),
            ),
            // Nested-named server entry names one server tool, not
            // every tool of that type.
            (
                vec![
                    json!({"type": "web_search_20250305", "name": "search_a"}),
                    json!({"type": "web_search_20250305", "name": "search_b"}),
                ],
                json!([{"type": "web_search_20250305",
                     "function": {"name": "search_a"}}]),
                "required",
                vec!["search_a"],
                "ANY",
                Some(vec!["search_a"]),
            ),
            // Disagreeing entry spellings allow nothing.
            (
                vec![json!({"type": "function", "function": {"name": "read"}})],
                json!([{"type": "function", "name": "read",
                     "function": {"name": "delete"}}]),
                "required",
                vec![],
                "NONE",
                None,
            ),
            // Blank flat name falls through to the server type.
            (vec![read_fn, server],
             json!([{"name": " ", "type": "web_search_20250305"}]),
             "required", vec!["web_search"], "ANY", Some(vec!["web_search"])),
            // Untyped custom container is a custom tool: a
            // function-only subset must not keep it, a custom
            // subset (or name-only entry) may.
            (vec![json!({"custom": {"name": "read"}})],
             json!([{"type": "function", "name": "read"}]), "required",
             vec![], "ANY", Some(vec!["read"])),
            (vec![json!({"custom": {"name": "read"}})],
             json!([{"type": "custom", "name": "read"}]), "required",
             vec!["read"], "ANY", Some(vec!["read"])),
            (vec![json!({"custom": {"name": "read"}})],
             json!([{"name": "read"}]), "required",
             vec!["read"], "ANY", Some(vec!["read"])),
            // Hybrid containers (both kinds, or a container of the
            // other kind than `type`) survive no kind-restricted
            // subset; only a name-only entry keeps them.
            (vec![json!({"function": {"name": "read"},
                         "custom": {"name": "read"}})],
             json!([{"type": "function", "name": "read"}]), "required",
             vec![], "ANY", Some(vec!["read"])),
            (vec![json!({"function": {"name": "read"},
                         "custom": {"name": "read"}})],
             json!([{"type": "custom", "name": "read"}]), "required",
             vec![], "ANY", Some(vec!["read"])),
            (vec![json!({"type": "function", "custom": {"name": "read"}})],
             json!([{"type": "function", "name": "read"}]), "required",
             vec![], "ANY", Some(vec!["read"])),
            (vec![json!({"type": "custom", "function": {"name": "read"}})],
             json!([{"type": "custom", "name": "read"}]), "required",
             vec![], "ANY", Some(vec!["read"])),
            (vec![json!({"function": {"name": "read"},
                         "custom": {"name": "read"}})],
             json!([{"name": "read"}]), "required",
             vec!["read"], "ANY", Some(vec!["read"])),
        ] {
            let out = openai_request_to_gemini(&json!({
                "messages": [], "tools": offered,
                "tool_choice": {"type": "allowed_tools", "mode": mode,
                                "tools": subset}
            }));
            let decls: Vec<&str> = out["tools"][0]["functionDeclarations"].as_array()
                .map(|a| a.iter().filter_map(|d| d["name"].as_str()).collect())
                .unwrap_or_default();
            assert_eq!(decls, want_decls, "subset {subset} mode {mode}: {out}");
            let cfg = &out["toolConfig"]["functionCallingConfig"];
            assert_eq!(cfg["mode"], want_mode, "subset {subset} mode {mode}: {out}");
            match want_names {
                Some(names) => assert_eq!(cfg["allowedFunctionNames"], json!(names),
                                          "subset {subset} mode {mode}: {out}"),
                None => assert!(cfg.get("allowedFunctionNames").is_none(),
                                "subset {subset} mode {mode}: {out}"),
            }
        }
    }
}

#[cfg(test)]
mod api_compat_edge_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_mode_and_sampling_params_reach_generation_config() {
        let g = openai_request_to_gemini(&json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "temperature": 2.5, "top_p": 1.4, "top_k": 20, "seed": 7,
            "presence_penalty": 0.5, "frequency_penalty": -0.5,
            "max_output_tokens": 123,
            "stop": ["a", "b", "c", "d", "e", "f", ""],
            "response_format": {"type": "json_schema", "json_schema": {
                "name": "r", "schema": {"type": "object",
                    "properties": {"x": {"type": "string", "additionalProperties": false}}}
            }}
        }));
        let cfg = &g["generationConfig"];
        assert_eq!(cfg["temperature"], 2.0);
        assert_eq!(cfg["topP"], 1.0);
        assert_eq!(cfg["topK"], 20);
        assert_eq!(cfg["seed"], 7);
        assert_eq!(cfg["presencePenalty"], 0.5);
        assert_eq!(cfg["frequencyPenalty"], -0.5);
        assert_eq!(cfg["maxOutputTokens"], 123);
        assert_eq!(cfg["stopSequences"].as_array().unwrap().len(), 5);
        assert_eq!(cfg["responseMimeType"], "application/json");
        assert_eq!(cfg["responseSchema"]["type"], "object");
    }

    #[test]
    fn reasoning_none_disables_thinking_on_flash_but_not_pro() {
        let g = openai_request_to_gemini(&json!({
            "model": "gemini-2.5-flash", "reasoning_effort": "none",
            "messages": [{"role": "user", "content": "hi"}]
        }));
        assert_eq!(
            g["generationConfig"]["thinkingConfig"]["thinkingBudget"], 0
        );
        let g = openai_request_to_gemini(&json!({
            "model": "gemini-2.5-pro", "reasoning_effort": "none",
            "messages": [{"role": "user", "content": "hi"}]
        }));
        assert!(g["generationConfig"].get("thinkingConfig").is_none());
    }

    #[test]
    fn consecutive_same_role_turns_merge_and_empty_turns_drop() {
        let g = openai_request_to_gemini(&json!({
            "messages": [
                {"role": "user", "content": "run both"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "a", "arguments": "{}"}},
                    {"id": "c2", "type": "function", "function": {"name": "b", "arguments": "{}"}}
                ]},
                {"role": "tool", "tool_call_id": "c1", "content": "1"},
                {"role": "tool", "tool_call_id": "c2", "content": "2"},
                {"role": "assistant", "content": ""}
            ],
            "tools": [
                {"type": "function", "function": {"name": "a"}},
                {"type": "function", "function": {"name": "b"}}
            ]
        }));
        let contents = g["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 3, "contents: {contents:?}");
        assert_eq!(contents[2]["role"], "user");
        let parts = contents[2]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["functionResponse"]["name"], "a");
        assert_eq!(parts[1]["functionResponse"]["name"], "b");
    }

    #[test]
    fn thought_parts_are_reasoning_and_tool_turn_finishes_as_tool_calls() {
        let o = gemini_response_to_openai(&json!({
            "candidates": [{"finishReason": "STOP", "content": {"parts": [
                {"text": "secret plan", "thought": true},
                {"functionCall": {"name": "f", "args": {"a": 1}}}
            ]}}],
            "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 5,
                              "thoughtsTokenCount": 7, "totalTokenCount": 22,
                              "cachedContentTokenCount": 4}
        }), "gemini-2.5-flash");
        let msg = &o["choices"][0]["message"];
        assert_eq!(msg["reasoning_content"], "secret plan");
        assert!(msg["content"].is_null());
        assert_eq!(o["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(o["usage"]["completion_tokens"], 12);
        assert_eq!(o["usage"]["total_tokens"], 22);
        assert_eq!(o["usage"]["prompt_tokens_details"]["cached_tokens"], 4);
        assert_eq!(
            o["usage"]["completion_tokens_details"]["reasoning_tokens"], 7
        );
    }

    #[test]
    fn usage_counts_saturate_and_clamp_negative_legs() {
        let u = gemini_usage_to_openai(&json!({
            "promptTokenCount": i64::MAX, "candidatesTokenCount": i64::MAX,
            "thoughtsTokenCount": 1
        }));
        assert_eq!(u["prompt_tokens"], i64::MAX);
        assert_eq!(u["completion_tokens"], i64::MAX);
        assert_eq!(u["total_tokens"], i64::MAX);
        assert_eq!(u["completion_tokens_details"]["reasoning_tokens"], 1);

        let u = gemini_usage_to_openai(&json!({
            "promptTokenCount": -5, "candidatesTokenCount": -2,
            "thoughtsTokenCount": -1, "totalTokenCount": -9,
            "cachedContentTokenCount": -3
        }));
        assert_eq!(u["prompt_tokens"], 0);
        assert_eq!(u["completion_tokens"], 0);
        assert_eq!(u["total_tokens"], 0);
        assert!(u.get("prompt_tokens_details").is_none());
        assert!(u.get("completion_tokens_details").is_none());
    }

    #[test]
    fn blocked_prompt_is_a_content_filter_not_an_empty_success() {
        let o = gemini_response_to_openai(&json!({
            "promptFeedback": {"blockReason": "SAFETY"}
        }), "gemini-2.5-flash");
        assert_eq!(o["choices"][0]["finish_reason"], "content_filter");
    }

    #[test]
    fn stream_emits_finish_and_usage_chunks() {
        let mut st = GeminiStreamState::default();
        let chunks = gemini_stream_to_openai_chunks(&json!({
            "candidates": [{"finishReason": "STOP", "content": {"parts": [
                {"text": "thinking", "thought": true},
                {"text": "hi"},
                {"functionCall": {"name": "f", "args": {}}}
            ]}}],
            "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 8,
                              "thoughtsTokenCount": 2, "totalTokenCount": 13}
        }), "m", "id1", 0, &mut st);
        assert_eq!(
            chunks[0]["choices"][0]["delta"]["reasoning_content"], "thinking"
        );
        let last = chunks.last().unwrap();
        assert_eq!(last["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(last["usage"]["completion_tokens"], 10);
        assert_eq!(last["usage"]["total_tokens"], 13);
        assert_eq!(st.finish.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn r30f_stream_repeated_finish_reason_emits_one_finish_chunk() {
        let mut st = GeminiStreamState::default();
        let mut finishes = 0;
        for text in ["a", "b", "c"] {
            let chunks = gemini_stream_to_openai_chunks(&json!({
                "candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": text}]}}]
            }), "m", "id1", 0, &mut st);
            finishes += chunks
                .iter()
                .filter(|c| !c["choices"][0]["finish_reason"].is_null())
                .count();
            // Content still flows after the first finish marker.
            assert!(chunks.iter().any(|c| c["choices"][0]["delta"]["content"] == text));
        }
        assert_eq!(finishes, 1);
    }

    #[test]
    fn stream_finish_without_content_parts_is_not_lost() {
        let mut st = GeminiStreamState::default();
        let chunks = gemini_stream_to_openai_chunks(&json!({
            "candidates": [{"finishReason": "SAFETY"}]
        }), "m", "id1", 0, &mut st);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0]["choices"][0]["finish_reason"], "content_filter");

        let mut st = GeminiStreamState::default();
        let chunks = gemini_stream_to_openai_chunks(&json!({
            "promptFeedback": {"blockReason": "PROHIBITED_CONTENT"}
        }), "m", "id1", 0, &mut st);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0]["choices"][0]["finish_reason"], "content_filter");
    }

    #[test]
    fn roxy1_gemini_n_seed_penalties_logprobs_and_multi_candidate() {
        let g = openai_request_to_gemini(&json!({
            "model": "m", "n": 3, "seed": 42, "logprobs": true, "top_logprobs": 5,
            "frequency_penalty": 0.5, "presence_penalty": -0.5,
            "messages": [{"role": "user", "content": "hi"}]
        }));
        let cfg = &g["generationConfig"];
        assert_eq!(cfg["candidateCount"], 3);
        assert_eq!(cfg["seed"], 42);
        assert_eq!(cfg["responseLogprobs"], true);
        assert_eq!(cfg["frequencyPenalty"], 0.5);

        let oai = gemini_response_to_openai(&json!({"candidates": [
            {"content": {"parts": [{"text": "one"}]}, "finishReason": "STOP"},
            {"content": {"parts": [{"text": "two"}]}, "finishReason": "STOP"}
        ]}), "m");
        assert_eq!(oai["choices"].as_array().unwrap().len(), 2);
        assert_eq!(oai["choices"][1]["index"], 1);
        assert!(oai["created"].as_i64().unwrap() > 0);
    }

}
