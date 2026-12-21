//! Deterministic content-routed transforms for LRC tool-output filtering.
//!
//! Each transform is pure (content in, content out), deterministic, and
//! either lossless (JSON minify, whitespace) or information-preserving with
//! an explicit marker (tabular JSON keeps every row/cell, Drain templating
//! keeps count + varying-field ranges, diff collapse keeps every +/- line).
//! Callers gate on never-worse and protected-fragment survival; transforms
//! here additionally self-check (reparse / row counts) and return `None`
//! when they cannot prove their own output is faithful.

use serde_json::Value;
use std::collections::HashMap;

/// True when every number lexeme in the document survives an f64
/// round-trip. serde_json parses high-precision numbers to f64, so
/// minifying `{"id":9007199254740993}` silently rewrote the id to
/// `9007199254740992.0` — the reparse self-check compared f64 to f64
/// and saw no change. More than 15 significant digits cannot be
/// trusted; bail and keep the document verbatim.
fn numbers_are_f64_safe(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                in_string = !in_string;
                i += 1;
            }
            b'\\' if in_string => i += 2,
            b'-' | b'0'..=b'9' if !in_string => {
                let start = i;
                while i < bytes.len()
                    && matches!(bytes[i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
                {
                    i += 1;
                }
                let token = &text[start..i];
                let mantissa = token.split(['e', 'E']).next().unwrap_or(token);
                let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
                let significant = digits.trim_start_matches('0').trim_end_matches('0');
                if significant.len() > 15 {
                    return false;
                }
            }
            _ => i += 1,
        }
    }
    true
}

/// Minify a single JSON document. Lossless at the value level: the output
/// reparses to an equal `Value` (key order preserved via serde_json's
/// `preserve_order`). Number lexemes may normalise (`1e2` -> `100.0`),
/// which is value-equal but not byte-equal; duplicate keys collapse to the
/// last, matching every JSON consumer's view.
pub fn json_minify(text: &str) -> Option<String> {
    if !numbers_are_f64_safe(text) {
        return None;
    }
    let t = text.trim();
    if !(t.starts_with('{') || t.starts_with('[')) {
        return None;
    }
    let v: Value = serde_json::from_str(t).ok()?;
    let out = serde_json::to_string(&v).ok()?;
    if out.len() >= t.len() {
        return None;
    }
    // Self-check: reparse must be value-equal.
    let back: Value = serde_json::from_str(&out).ok()?;
    if back != v {
        return None;
    }
    Some(out)
}

/// Tabular compaction of a uniform JSON array of flat objects:
/// header line naming the columns once, then one `|`-joined row per record.
/// Every row and cell value is preserved (nested values become minified
/// JSON cells); only the repeated key names and JSON punctuation go away.
/// Returns `None` unless the array is uniform enough that the encoding is
/// unambiguous, and unless it beats plain minification by a margin (the
/// output is no longer JSON, so it must earn that).
pub fn json_tabular(text: &str) -> Option<String> {
    if !numbers_are_f64_safe(text) {
        return None;
    }
    let t = text.trim();
    let v: Value = serde_json::from_str(t).ok()?;
    let arr = v.as_array()?;
    if arr.len() < 8 {
        return None;
    }
    let first = arr[0].as_object()?;
    if first.is_empty() || first.len() > 24 {
        return None;
    }
    let cols: Vec<&String> = first.keys().collect();
    if cols.iter().any(|c| c.contains('|') || c.contains('\n') || c.contains('\r')) {
        return None;
    }
    // Uniformity: every record is an object with exactly the same key set.
    for rec in arr {
        let obj = rec.as_object()?;
        if obj.len() != cols.len() || !cols.iter().all(|c| obj.contains_key(*c)) {
            return None;
        }
    }
    let cell = |val: &Value| -> Option<String> {
        let s = match val {
            // Null would render as an empty cell, indistinguishable
            // from an empty string; bail rather than lose the type.
            Value::Null => return None,
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n.to_string(),
            Value::String(s) => s.clone(),
            other => serde_json::to_string(other).ok()?,
        };
        // Cells must not contain the delimiter or newlines; escaping would
        // make the format ambiguous for a model reader, so bail instead.
        if s.contains('|') || s.contains('\n') || s.contains('\r') {
            return None;
        }
        Some(s)
    };
    let mut out = format!(
        "[omni-tabular rows={} cols={}]\n{}",
        arr.len(),
        cols.len(),
        cols.iter().map(|c| c.as_str()).collect::<Vec<_>>().join("|")
    );
    for rec in arr {
        let obj = rec.as_object().unwrap();
        let mut row = Vec::with_capacity(cols.len());
        for c in &cols {
            row.push(cell(&obj[*c])?);
        }
        out.push('\n');
        out.push_str(&row.join("|"));
    }
    // Must beat minified JSON by >=15% to justify losing JSON-ness.
    let minified = serde_json::to_string(&v).ok()?;
    if out.len() * 100 >= minified.len() * 85 {
        return None;
    }
    // Self-check: row count in output equals record count.
    if out.lines().count() != arr.len() + 2 {
        return None;
    }
    Some(out)
}

/// CSV/TSV tabular compaction: repeated constant columns are hoisted into
/// the header note and dropped from rows. Lossless: constants are stated
/// once. Only fires when a column is constant across >=90% of rows (the
/// exceptions keep their value via a trailing override note per row is
/// complex, so require 100% constant) and there are enough rows.
pub fn csv_hoist_constants(text: &str) -> Option<String> {
    let mut lines = text.lines();
    let header = lines.next()?;
    let delim = if header.contains('\t') { '\t' } else if header.contains(',') { ',' } else { return None };
    let cols: Vec<&str> = header.split(delim).collect();
    if cols.len() < 3 || cols.len() > 32 {
        return None;
    }
    let rows: Vec<Vec<&str>> = lines
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.split(delim).collect())
        .collect();
    if rows.len() < 20 || rows.iter().any(|r| r.len() != cols.len()) {
        return None;
    }
    // A cell containing a quote suggests quoted CSV; splitting naively
    // would corrupt it. Bail.
    if text.contains('"') {
        return None;
    }
    let mut constant: Vec<Option<&str>> = vec![None; cols.len()];
    let mut hoisted: Vec<usize> = Vec::new();
    for (ci, _) in cols.iter().enumerate() {
        let first = rows[0][ci];
        if !first.is_empty() && rows.iter().all(|r| r[ci] == first) {
            constant[ci] = Some(first);
            hoisted.push(ci);
        }
    }
    if hoisted.is_empty() {
        return None;
    }
    let keep: Vec<usize> = (0..cols.len()).filter(|i| constant[*i].is_none()).collect();
    if keep.is_empty() {
        return None;
    }
    let notes: Vec<String> = hoisted
        .iter()
        .map(|&ci| format!("{}={}", cols[ci], constant[ci].unwrap()))
        .collect();
    let mut out = format!(
        "[omni-csv rows={} constant: {}]\n{}",
        rows.len(),
        notes.join(", "),
        keep.iter().map(|&ci| cols[ci]).collect::<Vec<_>>().join(&delim.to_string())
    );
    for r in &rows {
        out.push('\n');
        out.push_str(&keep.iter().map(|&ci| r[ci]).collect::<Vec<_>>().join(&delim.to_string()));
    }
    if out.len() >= text.len() {
        return None;
    }
    Some(out)
}

/// Mask variable fields in a log line to form a Drain-style template key:
/// timestamps, dates, hex/UUID-ish ids, IPs, numbers, durations.
fn drain_template(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for tok in line.split_inclusive(|c: char| c.is_whitespace()) {
        let core = tok.trim_end();
        let trail = &tok[core.len()..];
        out.push_str(&mask_token(core));
        out.push_str(trail);
    }
    out
}

fn mask_token(tok: &str) -> String {
    if tok.is_empty() {
        return String::new();
    }
    // key=value: mask the value when it looks variable.
    if let Some((k, v)) = tok.split_once('=') {
        if is_variable(v) {
            return format!("{k}=<*>");
        }
        return tok.to_string();
    }
    if is_variable(tok) {
        return "<*>".to_string();
    }
    tok.to_string()
}

fn is_variable(tok: &str) -> bool {
    let t = tok.trim_matches(|c: char| matches!(c, ',' | ';' | ':' | '(' | ')' | '[' | ']'));
    if t.is_empty() {
        return false;
    }
    let digits = t.chars().filter(|c| c.is_ascii_digit()).count();
    // Pure numbers, decimals, durations, percentages.
    if t.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '%' | 'm' | 's' | 'h')) && digits > 0 {
        return true;
    }
    // Timestamps / dates / times.
    if digits >= 4 && t.contains(['-', ':', 'T', '/']) && t.chars().filter(|c| c.is_alphabetic()).count() <= 2 {
        return true;
    }
    // Hex ids / hashes (long, mixed digit+hex letter).
    if t.len() >= 8
        && t.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        && digits >= 2
        && t.chars().any(|c| c.is_ascii_alphabetic())
    {
        return true;
    }
    // worker-3, job_12345 style: alpha prefix + numeric suffix.
    if let Some(pos) = t.rfind(|c: char| c == '-' || c == '_') {
        let suffix = &t[pos + 1..];
        if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) {
            return true;
        }
    }
    false
}

/// Drain-style log templating: group lines by masked template; groups of
/// >= `min_group` collapse to one line carrying the template, the count,
/// and the first/last original examples so variable ranges stay visible.
/// Lines for which `keep_verbatim` is true (errors, protected) are never
/// grouped. Order is by first occurrence (deterministic, prefix-stable).
/// Returns (text, groups_collapsed).
pub fn drain_logs(
    text: &str,
    min_group: usize,
    keep_verbatim: &dyn Fn(&str) -> bool,
) -> Option<(String, usize)> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() < min_group * 2 {
        return None;
    }
    // template -> indices
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, line) in lines.iter().enumerate() {
        if line.trim().is_empty() || keep_verbatim(line) {
            continue;
        }
        let tpl = drain_template(line);
        if tpl == *line {
            continue; // nothing variable: exact dedup's job, not Drain's
        }
        if !groups.contains_key(&tpl) {
            order.push(tpl.clone());
        }
        groups.entry(tpl).or_default().push(i);
    }
    let big: Vec<&String> = order
        .iter()
        .filter(|t| groups[*t].len() >= min_group)
        .collect();
    if big.is_empty() {
        return None;
    }
    let mut collapsed_at: HashMap<usize, String> = HashMap::new();
    let mut skip: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for tpl in &big {
        let idxs = &groups[*tpl];
        let first = lines[idxs[0]];
        let last = lines[*idxs.last().unwrap()];
        let rendered = if first == last {
            format!("[omni-drain x{}] {}", idxs.len(), first)
        } else {
            format!("[omni-drain x{}] {} … {}", idxs.len(), first, last)
        };
        collapsed_at.insert(idxs[0], rendered);
        for &i in &idxs[1..] {
            skip.insert(i);
        }
    }
    let mut out_lines: Vec<String> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if skip.contains(&i) {
            continue;
        }
        if let Some(r) = collapsed_at.get(&i) {
            out_lines.push(r.clone());
        } else {
            out_lines.push(line.to_string());
        }
    }
    let out = out_lines.join("\n");
    if out.len() >= text.len() {
        return None;
    }
    Some((out, big.len()))
}

/// Collapse long context runs in a unified diff. Every `+`/`-` line and
/// every header (`diff --git`, `---`, `+++`, `@@`) is kept verbatim;
/// context runs longer than `keep_context` (split head/tail around the
/// change) collapse to an exact-count marker. Lossy only in context,
/// which is reconstructible from the file; the patch semantics survive.
pub fn diff_collapse_context(text: &str, keep_context: usize) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    if !lines.iter().any(|l| l.starts_with("@@")) {
        return None;
    }
    let is_change = |l: &str| {
        (l.starts_with('+') && !l.starts_with("+++"))
            || (l.starts_with('-') && !l.starts_with("---"))
    };
    let is_header = |l: &str| {
        l.starts_with("diff --git")
            || l.starts_with("---")
            || l.starts_with("+++")
            || l.starts_with("@@")
            || l.starts_with("index ")
            || l.starts_with("new file")
            || l.starts_with("deleted file")
            || l.starts_with("rename ")
            || l.starts_with("similarity ")
            || l.starts_with("Binary files")
    };
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    let mut collapsed = 0usize;
    while i < lines.len() {
        let l = lines[i];
        if is_change(l) || is_header(l) {
            out.push(l.to_string());
            i += 1;
            continue;
        }
        // context run
        let start = i;
        while i < lines.len() && !is_change(lines[i]) && !is_header(lines[i]) {
            i += 1;
        }
        let run = &lines[start..i];
        if run.len() <= keep_context * 2 + 1 {
            out.extend(run.iter().map(|s| s.to_string()));
        } else {
            out.extend(run[..keep_context].iter().map(|s| s.to_string()));
            let elided = run.len() - keep_context * 2;
            out.push(format!("[omni-diff-context elided {elided} lines]"));
            out.extend(run[run.len() - keep_context..].iter().map(|s| s.to_string()));
            collapsed += elided;
        }
    }
    if collapsed == 0 {
        return None;
    }
    let out = out.join("\n");
    if out.len() >= text.len() {
        return None;
    }
    Some(out)
}

/// Strip HTML boilerplate: script/style/nav/header/footer/aside blocks and
/// tags, keeping text content. Only fires on clearly-HTML input. Entities
/// for the common five are decoded; whitespace is collapsed.
pub fn html_to_text(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    // Only clearly-HTML documents: a bare <div> is just as likely JSX
    // source, whose classNames/handlers/structure are the content.
    if !(lower.contains("<html") || lower.contains("<!doctype html") || lower.contains("<body")) {
        return None;
    }
    if text.contains("className=")
        || text.contains("onClick=")
        || text.contains("onChange=")
        || lower.contains("import react")
        || text.contains("export default function")
        || text.contains("=> {")
    {
        return None;
    }
    let mut s = text.to_string();
    // header/footer/nav/aside text is content the reader may need;
    // only non-textual blocks are stripped.
    for tag in ["script", "style", "noscript", "svg"] {
        loop {
            let l = s.to_ascii_lowercase();
            let Some(start) = l.find(&format!("<{tag}")) else { break };
            let Some(end_rel) = l[start..].find(&format!("</{tag}>")) else { break };
            let end = start + end_rel + tag.len() + 3;
            s.replace_range(start..end, " ");
        }
    }
    // Preserve link targets: hrefs were deleted with the tags.
    {
        let mut rewritten = String::with_capacity(s.len());
        let mut rest = s.as_str();
        loop {
            let lower_rest = rest.to_ascii_lowercase();
            let Some(start) = lower_rest.find("<a ") else {
                rewritten.push_str(rest);
                break;
            };
            let Some(tag_end_rel) = rest[start..].find('>') else {
                rewritten.push_str(rest);
                break;
            };
            let tag = &rest[start..start + tag_end_rel];
            let href = ["href=\"", "href='"].iter().find_map(|needle| {
                let at = tag.to_ascii_lowercase().find(needle)? + needle.len();
                let quote = needle.chars().last().unwrap();
                let end = tag[at..].find(quote)? + at;
                Some(tag[at..end].to_string())
            });
            rewritten.push_str(&rest[..start]);
            rewritten.push_str(&rest[start..start + tag_end_rel + 1]);
            rest = &rest[start + tag_end_rel + 1..];
            if let Some(href) = href {
                if !href.is_empty() && !href.starts_with('#') {
                    // Append after the link text: find </a>.
                    let lower2 = rest.to_ascii_lowercase();
                    if let Some(close) = lower2.find("</a>") {
                        rewritten.push_str(&rest[..close]);
                        rewritten.push_str(&format!(" ({href})"));
                        rest = &rest[close..];
                    }
                }
            }
        }
        s = rewritten;
    }
    // Block-level tags become newlines, other tags vanish.
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '<' {
            let mut tag = String::new();
            for c2 in chars.by_ref() {
                if c2 == '>' {
                    break;
                }
                tag.push(c2);
            }
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase();
            if matches!(name.as_str(), "p" | "div" | "br" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "section" | "article" | "main") {
                out.push('\n');
            } else {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    let out = out
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");
    let out = collapse_whitespace(&out);
    if out.len() >= text.len() || out.trim().is_empty() {
        return None;
    }
    Some(out)
}

/// Lossless-ish whitespace normalisation for prose/log text: trailing
/// whitespace per line, 3+ blank lines -> 1 blank line, runs of spaces
/// (not leading indentation) -> single space. Never call on code/diff/JSON.
pub fn collapse_whitespace(text: &str) -> String {
    let mut out_lines: Vec<String> = Vec::new();
    let mut blank_run = 0usize;
    for line in text.lines() {
        let trimmed_end = line.trim_end();
        if trimmed_end.trim().is_empty() {
            blank_run += 1;
            if blank_run <= 1 {
                out_lines.push(String::new());
            }
            continue;
        }
        blank_run = 0;
        // Preserve leading indent, collapse interior space runs.
        let indent_len = trimmed_end.len() - trimmed_end.trim_start().len();
        let (indent, rest) = trimmed_end.split_at(indent_len);
        let mut collapsed = String::with_capacity(rest.len());
        let mut prev_space = false;
        for c in rest.chars() {
            if c == ' ' || c == '\t' {
                if !prev_space {
                    collapsed.push(' ');
                }
                prev_space = true;
            } else {
                collapsed.push(c);
                prev_space = false;
            }
        }
        out_lines.push(format!("{indent}{collapsed}"));
    }
    while out_lines.first().is_some_and(|l| l.is_empty()) {
        out_lines.remove(0);
    }
    while out_lines.last().is_some_and(|l| l.is_empty()) {
        out_lines.pop();
    }
    out_lines.join("\n")
}

/// Exact repeated-paragraph dedup within one block: paragraphs (blank-line
/// separated, >=120 chars) seen before collapse to a marker. First
/// occurrence kept verbatim; order preserved. Prefix-stable.
pub fn dedupe_paragraphs(text: &str) -> Option<String> {
    let paras: Vec<&str> = text.split("\n\n").collect();
    if paras.len() < 3 {
        return None;
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<String> = Vec::new();
    let mut collapsed = 0usize;
    for (i, p) in paras.iter().enumerate() {
        let key = p.trim().to_string();
        if key.chars().count() >= 120 {
            if let Some(first) = seen.get(&key) {
                out.push(format!(
                    "[omni-duplicate paragraph identical to paragraph {} · {} chars]",
                    first + 1,
                    key.chars().count()
                ));
                collapsed += 1;
                continue;
            }
            seen.insert(key, i);
        }
        out.push(p.to_string());
    }
    if collapsed == 0 {
        return None;
    }
    let out = out.join("\n\n");
    if out.len() >= text.len() {
        return None;
    }
    Some(out)
}

/// Near-duplicate line dedup: lines whose masked template (Drain masking)
/// repeats with only variable fields changed, below Drain's group size,
/// are *not* collapsed here — that is Drain's job with counts. This
/// instead removes exact duplicate non-consecutive lines beyond the
/// second occurrence, keeping first two (a repeat can be signal; the
/// fifth identical line rarely is). Error/protected lines exempt via
/// `keep_verbatim`.
pub fn dedupe_repeated_lines(
    text: &str,
    keep_verbatim: &dyn Fn(&str) -> bool,
) -> Option<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut out: Vec<String> = Vec::new();
    let mut removed = 0usize;
    for line in text.lines() {
        let t = line.trim();
        if t.chars().count() >= 24 && !keep_verbatim(line) {
            let n = counts.entry(t).or_insert(0);
            *n += 1;
            if *n > 2 {
                removed += 1;
                continue;
            }
        }
        out.push(line.to_string());
    }
    if removed == 0 {
        return None;
    }
    out.push(format!("[omni-dedup removed {removed} repeated lines]"));
    let out = out.join("\n");
    if out.len() >= text.len() {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_minify_is_value_lossless() {
        let pretty = "{\n  \"b\": [1, 2.0, 1e2],\n  \"a\": {\"x\": \"y z\"}\n}";
        let out = json_minify(pretty).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap(),
            serde_json::from_str::<Value>(pretty).unwrap()
        );
        assert!(out.starts_with("{\"b\""), "key order preserved: {out}");
        assert!(json_minify("{\"a\":1}").is_none(), "already minimal");
        assert!(json_minify("not json").is_none());
    }

    #[test]
    fn json_minify_refuses_high_precision_numbers() {
        let doc = "{\n  \"id\": 9007199254740993,\n  \"note\": \"keep me verbatim please\"\n}";
        assert!(json_minify(doc).is_none(), "id would be rewritten by f64");
        let ok = "{\n  \"id\": 900719925474099,\n  \"note\": \"fine\"\n}";
        assert!(json_minify(ok).is_some());
    }

    #[test]
    fn tabular_keeps_every_row_and_cell() {
        let recs: Vec<Value> = (0..30)
            .map(|i| serde_json::json!({"id": i, "customer": format!("cust_{i}"), "region": "eu-west", "total": i * 3, "note": "standard delivery, no special handling"}))
            .collect();
        let pretty = serde_json::to_string_pretty(&Value::Array(recs)).unwrap();
        let out = json_tabular(&pretty).unwrap();
        assert!(out.contains("29|cust_29|eu-west|87|standard delivery, no special handling"));
        assert_eq!(out.lines().count(), 32);
        // non-uniform bails
        let bad = serde_json::to_string_pretty(&serde_json::json!([{"a":1},{"a":1,"b":2},{"a":1},{"a":1},{"a":1},{"a":1},{"a":1},{"a":1},{"a":1}])).unwrap();
        assert!(json_tabular(&bad).is_none());
        // delimiter in cell bails
        let pipe: Vec<Value> = (0..10).map(|i| serde_json::json!({"a": format!("x|y{i}"), "b": "long repeated value here"})).collect();
        assert!(json_tabular(&serde_json::to_string_pretty(&Value::Array(pipe)).unwrap()).is_none());
    }

    #[test]
    fn csv_hoists_constant_columns() {
        let mut csv = String::from("id,customer,region,note\n");
        for i in 0..40 {
            csv.push_str(&format!("{},cust_{},eu-west,standard delivery no special handling\n", 1000 + i, i));
        }
        let out = csv_hoist_constants(&csv).unwrap();
        assert!(out.contains("region=eu-west"));
        assert!(out.contains("note=standard delivery no special handling"));
        assert!(out.contains("1039,cust_39"));
        assert!(!out.contains("eu-west,standard"), "constants removed from rows");
    }

    #[test]
    fn drain_collapses_repetitive_logs_keeps_errors() {
        let mut log = String::new();
        for i in 0..100 {
            log.push_str(&format!("2026-12-18T01:{:02}:00Z INFO worker-{} processed job {} in {}ms status=ok\n", i % 60, i % 4, 9000 + i, 10 + i % 30));
        }
        log.push_str("ERROR connection refused to db-03:5432\n");
        let (out, groups) = drain_logs(&log, 8, &|l| l.contains("ERROR")).unwrap();
        assert_eq!(groups, 1);
        assert!(out.contains("[omni-drain x100]"));
        assert!(out.contains("ERROR connection refused to db-03:5432"));
        assert!(out.len() < log.len() / 4);
    }

    #[test]
    fn diff_collapse_keeps_all_changes() {
        let mut diff = String::from("diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -1,30 +1,30 @@\n");
        for i in 0..14 { diff.push_str(&format!(" context {i}\n")); }
        diff.push_str("-let limit = 100;\n+let limit = 250;\n");
        for i in 14..28 { diff.push_str(&format!(" context {i}\n")); }
        let out = diff_collapse_context(&diff, 3).unwrap();
        assert!(out.contains("-let limit = 100;"));
        assert!(out.contains("+let limit = 250;"));
        assert!(out.contains("[omni-diff-context elided"));
        assert!(out.contains("@@ -1,30 +1,30 @@"));
    }

    #[test]
    fn html_strips_boilerplate_keeps_text() {
        let html = "<html><body><nav><a href='/a'>A</a><a href='/b'>B</a></nav><main><h1>Retry policy</h1><p>the retry cap is 9 attempts, not 10</p></main><footer>copyright</footer><script>var x=1;</script></body></html>";
        let out = html_to_text(html).unwrap();
        assert!(out.contains("the retry cap is 9 attempts, not 10"));
        // Footer/header text is content, not boilerplate to delete
        // silently (Roxy row 34); script bodies still go.
        assert!(out.contains("copyright"));
        assert!(!out.contains("var x"));
        assert!(out.contains("(/a)"), "link hrefs preserved: {out}");
    }

    #[test]
    fn whitespace_and_paragraph_dedup() {
        let para = "This is a long boilerplate paragraph that repeats across turns and carries no new information at all for the reader of this conversation history.";
        let text = format!("{para}\n\n\n\nmiddle   content   here  \n\n{para}\n\n{para}");
        let out = dedupe_paragraphs(&text).unwrap();
        assert_eq!(out.matches("boilerplate paragraph").count(), 1);
        assert!(out.contains("[omni-duplicate paragraph"));
        let ws = collapse_whitespace(&text);
        assert!(!ws.contains("   "));
        assert!(!ws.contains("\n\n\n"));
    }

    #[test]
    fn repeated_lines_capped_at_two() {
        let line = "warning: unused variable `tmp` in module payments";
        let text = format!("{line}\n{line}\n{line}\n{line}\nunique tail line here ok");
        let out = dedupe_repeated_lines(&text, &|_| false).unwrap();
        assert_eq!(out.matches("unused variable").count(), 2);
        assert!(out.contains("removed 2 repeated lines"));
    }
}
