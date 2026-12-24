//! Union extractors: hand-rolled port of the extra candidate
//! sources harness7 unions with extractor v3 —
//! `extract_prose2` / `extract_sql` / `extract_fallback_url`
//! (harness2.py) and `extract_vf` (harness5.py), in build_union.py
//! order: prose2, vf, sql, fallback. Same finditer semantics as
//! `extractor.rs`; contexts are true original-text windows
//! (64 chars before the value, 40 after), as in Python.

use super::extractor::{quoted, token_run, val_token, RawCand, Scan};

const STOP: &[&str] = &[
    "the",
    "this",
    "that",
    "must",
    "should",
    "expired",
    "reset",
    "field",
    "count",
    "length",
    "policy",
    "manager",
    "hash",
    "value",
    "required",
    "missing",
    "invalid",
    "unset",
    "rotated",
    "stored",
    "configured",
    "documentation",
    "example",
    "true",
    "false",
    "null",
    "none",
    "undefined",
    "yes",
    "no",
    "enabled",
    "disabled",
    "your",
    "enter",
    "here",
    "same",
    "still",
    "changed",
    "not",
    "never",
    "always",
    "often",
    "usually",
    "different",
    "another",
];

const PLACE_MARK: &[&str] = &[
    "your_",
    "your-",
    "example",
    "sample",
    "demo",
    "fake",
    "mock",
    "dummy",
    "changeme",
    "change_me",
    "insert",
    "replace_me",
    "replace-",
    "todo",
    "redacted",
    "xxxx",
    "****",
    "placeholder",
    "not_a_real",
    "notareal",
    "test123",
    "password123",
    "letmein",
    "hunter2",
    "lorem",
    "foobar",
    "masked",
    "sk-...",
    "default_password",
    "temp_password",
];

fn strip(v: &str) -> &str {
    v.trim()
        .trim_matches(['`', '"', '\''])
        .trim_end_matches(['.', ',', ';', ':'])
        .trim_matches(['`', '"', '\''])
}

/// harness2 `placeholderish` (STOP + PLACE_MARK + Goblin
/// `_placeholderish` from round2/predict.py).
pub(super) fn placeholderish(v: &str) -> bool {
    let s = strip(v);
    let low = s.to_lowercase();
    if STOP.contains(&low.as_str()) {
        return true;
    }
    if PLACE_MARK.iter().any(|m| low.contains(m)) {
        return true;
    }
    goblin_placeholderish(s)
}

const PLACE: &[&str] = &[
    "example",
    "placeholder",
    "changeme",
    "change_me",
    "redacted",
    "your_",
    "your-",
    "yourkey",
    "insert",
    "replace_me",
    "replace-",
    "dummy",
    "sample",
    "fake",
    "mock",
    "xxxx",
    "todo",
    "test123",
    "abc123",
    "letmein",
    "password123",
    "os.environ",
    "getenv",
    "process.env",
    "not_a_real",
    "notareal",
    "lorem",
    "foobar",
    "hunter2",
    "demo_key",
    "demo-key",
    "masked",
    "sk-...",
    "****",
    "••••",
    "1234567890abcdef",
    "abcdefghij",
    "qwerty123",
    "admin123",
    "default_password",
    "temp_password",
    "temporary_password",
    "...",
    "vault:",
    "op://",
    "env[",
    "secrets.",
    "getenv(",
    "undefined",
    "null_value",
    "none_value",
];

const PLACE_EXACT: &[&str] = &[
    "changeme",
    "password",
    "password1",
    "password123",
    "letmein",
    "hunter2",
    "qwerty",
    "123456",
    "12345678",
    "123456789",
    "admin",
    "secret",
    "test",
    "demo",
    "example",
    "placeholder",
    "redacted",
    "null",
    "none",
    "undefined",
    "todo",
    "xxx",
    "your_key",
    "yourkey",
    "insert_here",
    "replace_me",
    "n/a",
    "na",
    "tbd",
    "unknown",
    "missing",
    "required",
    "unset",
];

fn wordy_placeholder(v: &str) -> bool {
    let low = v.to_lowercase();
    let segs: Vec<&str> = low
        .split(['_', '-', '.'])
        .filter(|s| !s.is_empty())
        .collect();
    if segs.len() < 2 {
        return false;
    }
    if !segs
        .iter()
        .all(|s| s.chars().all(|c| c.is_alphabetic()) || s.chars().all(|c| c.is_numeric()))
    {
        return false;
    }
    if v != low && v != v.to_uppercase() {
        return false;
    }
    const MARKERS: &[&str] = &[
        "your",
        "enter",
        "insert",
        "replace",
        "example",
        "sample",
        "demo",
        "test",
        "fake",
        "dummy",
        "mock",
        "placeholder",
        "here",
        "todo",
        "changeme",
        "redacted",
        "goes",
        "put",
        "add",
        "set",
        "use",
        "the",
        "my",
        "a",
        "an",
    ];
    segs.iter().any(|s| MARKERS.contains(s))
        && segs.iter().any(|s| {
            [
                "key",
                "token",
                "secret",
                "password",
                "api",
                "here",
                "example",
                "placeholder",
                "credential",
                "auth",
            ]
            .contains(s)
        })
}

fn goblin_placeholderish(v: &str) -> bool {
    let low = v.to_lowercase();
    if PLACE_EXACT.contains(&low.as_str()) || wordy_placeholder(v) {
        return true;
    }
    if PLACE.iter().any(|p| low.contains(p)) {
        return true;
    }
    if low.starts_with(['<'])
        || low.starts_with("${")
        || low.starts_with("{{")
        || low.starts_with("$(")
        || low.ends_with('>')
    {
        return true;
    }
    let chars: Vec<char> = v.chars().collect();
    if chars.len() >= 4
        && chars
            .iter()
            .all(|c| matches!(c, '*' | 'x' | 'X' | '.' | '-' | '_' | '•'))
    {
        return true;
    }
    let mut uniq: Vec<char> = chars.clone();
    uniq.sort_unstable();
    uniq.dedup();
    if uniq.len() <= 3 && chars.len() >= 8 {
        return true;
    }
    if chars.len() >= 6 && chars[..6].iter().all(|&c| c == chars[0]) {
        return true; // (.)\1{5,}.*
    }
    if chars.len() >= 12 {
        let seq = chars
            .windows(2)
            .filter(|w| w[1] as i64 - w[0] as i64 == 1)
            .count();
        if seq as f64 >= 0.85 * (chars.len() - 1) as f64 {
            return true;
        }
    }
    chars.len() >= 8
        && chars
            .iter()
            .filter(|c| matches!(c, '*' | '•' | '.' | 'x' | 'X'))
            .count() as f64
            >= 0.5 * chars.len() as f64
}

const KNOWN_PREFIXES: &[&str] = &[
    "sk-ant-",
    "sk-or-v1-",
    "sk-proj-",
    "sk_live_",
    "sk_test_",
    "rk_live_",
    "rk_test_",
    "whsec_",
    "gsk_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxs-",
    "AKIA",
    "ASIA",
    "AIza",
    "hf_",
    "r8_",
    "pplx-",
    "xai-",
    "dop_v1_",
    "npm_",
    "pypi-",
    "shpat_",
    "lin_api_",
    "sbp_",
    "sk-",
];

fn known_search(v: &str) -> bool {
    // KNOWN regex: prefix + [A-Za-z0-9_\-]{8,}
    for (i, _) in v.char_indices() {
        for p in KNOWN_PREFIXES {
            if let Some(rest) = v[i..].strip_prefix(p) {
                if rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                    .count()
                    >= 8
                {
                    return true;
                }
            }
        }
    }
    false
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// harness2 `is_reference` (before/after only matter for REF_CTX;
/// union callers pass empty context except where Python does).
pub(super) fn is_reference(cand: &str, before: &str) -> bool {
    let v = strip(cand);
    if known_search(v) {
        return false;
    }
    if literal_fallback(v) {
        return false;
    }
    if let Some(i) = v.find("://") {
        let rest = &v[i + 3..];
        if let Some(at) = rest.find('@') {
            let userinfo = &rest[..at];
            if userinfo.contains(':')
                && !v.contains("${")
                && !userinfo.rsplit(':').next().unwrap_or("").contains('$')
            {
                return false;
            }
        }
    }
    if ref_full(v) {
        return true;
    }
    // ${VAR:-...} / ${VAR:=...}
    if let Some(inner) = v.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        let name_end = inner
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(inner.len());
        if is_ident(&inner[..name_end])
            && (name_end == inner.len()
                || inner[name_end..].starts_with(":-")
                || inner[name_end..].starts_with(":="))
        {
            return true;
        }
    }
    let tail: String = before
        .chars()
        .rev()
        .take(80)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let tail_low = tail.to_lowercase();
    const REF_CTX: &[&str] = &[
        "process.env.",
        "os.environ[",
        "os.environ.get(",
        "os.getenv(",
        "getenv(",
        "env[",
        "system.getenv(",
        "${",
        "{{",
        "vault:",
        "op://",
    ];
    let ctx_hit = REF_CTX.iter().any(|p| {
        tail_low.ends_with(p)
            || tail_low.ends_with(&format!("{p}\""))
            || tail_low.ends_with(&format!("{p}'"))
    }) || ["secretref", "valuefrom", "configmapkeyref", "secretkeyref"]
        .iter()
        .any(|k| {
            // key \s*[:=] \s* ["']?$
            if let Some(i) = tail_low.rfind(k) {
                let rest = tail_low[i + k.len()..].trim();
                matches!(rest, ":" | "=" | ":\"" | "='" | "=\"")
            } else {
                false
            }
        });
    ctx_hit
        && !v.is_empty()
        && v.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn literal_fallback(v: &str) -> bool {
    // (?:\|\||:-|:=|,|\+)\s*["']?([A-Za-z0-9][A-Za-z0-9!@#$%^&*_\-.]{5,})
    let chars: Vec<char> = v.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let sep_len = if chars[i..].starts_with(&['|', '|'])
            || chars[i..].starts_with(&[':', '-'])
            || chars[i..].starts_with(&[':', '='])
        {
            2
        } else if chars[i] == ',' || chars[i] == '+' {
            1
        } else {
            i += 1;
            continue;
        };
        let mut p = i + sep_len;
        while p < chars.len() && chars[p].is_whitespace() {
            p += 1;
        }
        if p < chars.len() && matches!(chars[p], '"' | '\'') {
            p += 1;
        }
        let start = p;
        while p < chars.len()
            && (chars[p].is_ascii_alphanumeric()
                || matches!(
                    chars[p],
                    '!' | '@' | '#' | '$' | '%' | '^' | '&' | '*' | '_' | '-' | '.'
                ))
        {
            p += 1;
        }
        if p - start >= 6 && chars[start].is_ascii_alphanumeric() {
            let lit: String = chars[start..p]
                .iter()
                .collect::<String>()
                .trim_end_matches(['"', '\'', '}', ')', ']'])
                .to_string();
            if !lit.is_empty()
                && !placeholderish(&lit)
                && !(lit.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                    && lit
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
            {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn ref_full(v: &str) -> bool {
    let low = v.to_lowercase();
    // $VAR, ${VAR}, {{...}}, %VAR%, $env:VAR, :VAR, ?VAR
    if let Some(rest) = v.strip_prefix('$') {
        if is_ident(rest) {
            return true;
        }
        if let Some(inner) = rest.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            if is_ident(inner) || (inner.starts_with('{') && inner.ends_with('}')) {
                return true;
            }
        }
        if let Some(rest) = low.strip_prefix("$env:") {
            if is_ident(rest) {
                return true;
            }
        }
    }
    if v.starts_with("{{") && v.ends_with("}}") {
        return true;
    }
    if let Some(inner) = v.strip_prefix('%').and_then(|s| s.strip_suffix('%')) {
        if is_ident(inner) {
            return true;
        }
    }
    for p in [
        "process.env.",
        "os.environ[",
        "os.environ.get(",
        "os.getenv(",
        "getenv(",
        "env[",
        "system.getenv(",
    ] {
        if low.starts_with(p) {
            let rest = &v[p.len()..];
            let ok = match p {
                "process.env." => is_ident(rest),
                "os.environ[" | "env[" => rest.ends_with(']'),
                _ => rest.ends_with(')'),
            };
            if ok {
                return true;
            }
        }
    }
    for p in ["vault:", "op:", "env:", "secret:", "config:"] {
        if low.starts_with(p) && !v[p.len()..].chars().any(char::is_whitespace) && v.len() > p.len()
        {
            return true;
        }
    }
    for p in [
        "config",
        "settings",
        "secrets",
        "credentials",
        "env",
        "props",
        "properties",
    ] {
        if let Some(rest) = low.strip_prefix(p) {
            if rest.starts_with('.') && rest[1..].split('.').all(is_ident) && rest.len() > 1 {
                return true;
            }
        }
    }
    (v.starts_with(':') || v.starts_with('?')) && is_ident(&v[1..])
}

// ------------------------------------------------------------- prose2

/// SECRET_WORD incl. `api[ _-]?key` alternative in regex order:
/// password|passphrase|passcode|api[ _-]?key|token|secret|credential
fn secret_word_at(scan: &Scan, pos: usize) -> Option<usize> {
    secret_word_at_inner(scan, pos, true)
}

/// Fallback label regex has no `\b` anchors in Python
/// (`(password|...|credential)[^\n]{0,80}?...`), so `credential`
/// matches inside `credentials` and `password` inside
/// `ftp_password`; that consumption order is load-bearing.
fn secret_word_at_noboundary(scan: &Scan, pos: usize) -> Option<usize> {
    secret_word_at_inner(scan, pos, false)
}

fn secret_word_at_inner(scan: &Scan, pos: usize, boundary: bool) -> Option<usize> {
    if boundary && !scan.boundary_before(pos) {
        return None;
    }
    for w in ["password", "passphrase", "passcode"] {
        if let Some(e) = scan.eq_ci(pos, w) {
            if !boundary || scan.boundary_after(e) {
                return Some(e);
            }
        }
    }
    if let Some(e) = scan.eq_ci(pos, "api") {
        let mut p = e;
        if matches!(scan.get(p), Some(' ' | '_' | '-')) {
            p += 1;
        }
        if let Some(e2) = scan.eq_ci(p, "key") {
            if !boundary || scan.boundary_after(e2) {
                return Some(e2);
            }
        }
    }
    for w in ["token", "secret", "credential"] {
        if let Some(e) = scan.eq_ci(pos, w) {
            if !boundary || scan.boundary_after(e) {
                return Some(e);
            }
        }
    }
    None
}

pub(super) fn extract_prose2(scan: &mut Scan) -> Vec<RawCand> {
    let mut out: Vec<RawCand> = Vec::new();
    let mut pos = 0;
    while pos < scan.len() {
        if scan.expired(pos) {
            break;
        }
        let m = (|| {
            let lend = secret_word_at(scan, pos)?;
            // optional for-phrase tried first (greedy), then without
            for after_for in for_phrase_ends(scan, lend) {
                if let Some(r) = prose2_tail(scan, pos, after_for) {
                    return Some(r);
                }
            }
            prose2_tail(scan, pos, lend)
        })();
        match m {
            Some((cand, end)) => {
                if let Some(c) = cand {
                    out.push(c);
                }
                pos = end.max(pos + 1);
            }
            None => pos += 1,
        }
    }
    out.truncate(8);
    out
}

fn for_phrase_ends(scan: &Scan, pos: usize) -> Vec<usize> {
    let mut ends = Vec::new();
    let p = scan.skip_space(pos);
    if p == pos {
        return ends;
    }
    let Some(p) = scan.eq_ci(p, "for") else {
        return ends;
    };
    let p2 = scan.skip_space(p);
    if p2 == p {
        return ends;
    }
    let mut starts = vec![p2];
    for art in ["the", "my", "our"] {
        if let Some(e) = scan.eq_ci(p2, art) {
            let after = scan.skip_space(e);
            if after > e {
                starts.insert(0, after); // article present tried first
            }
        }
    }
    for start in starts {
        let mut p = start;
        for words in 0..4 {
            let wstart = p;
            while p < scan.len()
                && p - wstart < 20
                && (super::extractor::is_word(scan.chars[p]) || scan.chars[p] == '-')
            {
                p += 1;
            }
            if p == wstart {
                break;
            }
            ends.push(p);
            if words == 3 {
                break;
            }
            let q = scan.skip_space(p);
            if q == p {
                break;
            }
            p = q;
        }
    }
    // greedy: longest first, dedup
    ends.sort_unstable_by(|a, b| b.cmp(a));
    ends.dedup();
    ends
}

fn prose2_tail(scan: &Scan, mstart: usize, pos: usize) -> Option<(Option<RawCand>, usize)> {
    let p = scan.skip_space(pos);
    if p == pos {
        return None;
    }
    let p = scan.eq_ci(p, "is").or_else(|| scan.eq_ci(p, "equals"))?;
    let p2 = scan.skip_space(p);
    if p2 == p {
        return None;
    }
    // value: "([^"]{4,64})"|'([^']{4,64})'|([^\s"'`,;<>()\[\]{}|]{4,64})
    let (vstart, vend, end) = if let Some((s, e, end)) = quoted(scan, p2, '"', 4, 64) {
        (s, e, end)
    } else if let Some((s, e, end)) = quoted(scan, p2, '\'', 4, 64) {
        (s, e, end)
    } else {
        let end = val_token(scan, p2, 4, 64)?;
        (p2, end, end)
    };
    let v = scan
        .slice(vstart, vend)
        .trim_end_matches(['.', ',', ';', ':', '!', '?'])
        .to_string();
    let cand = if STOP.contains(&v.to_lowercase().as_str()) || placeholderish(&v) {
        None
    } else {
        Some((
            v,
            // before = text[max(0, mstart-64):vstart]
            scan.slice(mstart.saturating_sub(64), vstart),
            scan.after_ctx(end, 40),
            0,
            "prose2",
        ))
    };
    Some((cand, end))
}

// ------------------------------------------------------------- vf

pub(super) fn extract_vf(scan: &mut Scan) -> Vec<RawCand> {
    let mut out: Vec<RawCand> = Vec::new();
    // pattern 1: (?:^|\buse\s+) value \s+as\s+(the|my|our)\s+SECRET_WORD\b
    let mut pos = 0;
    while pos < scan.len() {
        if scan.expired(pos) {
            break;
        }
        let vpos = if pos == 0 {
            Some(0)
        } else if let Some(e) = scan.word_at(pos, "use") {
            let p = scan.skip_space(e);
            if p > e {
                Some(p)
            } else {
                None
            }
        } else {
            None
        };
        let m = vpos.and_then(|vp| vf_tail(scan, vp, "as"));
        match m {
            Some((cand, end)) => {
                if let Some(c) = cand {
                    out.push(c);
                }
                pos = end.max(pos + 1);
            }
            None => pos += 1,
        }
    }
    // pattern 2: value \s+is\s+(the|my|our)\s+SECRET_WORD\b
    let mut pos = 0;
    while pos < scan.len() {
        if scan.expired(pos) {
            break;
        }
        match vf_tail(scan, pos, "is") {
            Some((cand, end)) => {
                if let Some(c) = cand {
                    out.push(c);
                }
                pos = end.max(pos + 1);
            }
            None => pos += 1,
        }
    }
    out.truncate(8);
    out
}

fn vf_tail(scan: &Scan, pos: usize, verb: &str) -> Option<(Option<RawCand>, usize)> {
    // value: "([^"]{4,64})"|'([^']{4,64})'|([^\s"'`,;<>()\[\]{}|]{4,64})
    let (vstart, vend, vend_match) = if let Some((s, e, end)) = quoted(scan, pos, '"', 4, 64) {
        (s, e, end)
    } else if let Some((s, e, end)) = quoted(scan, pos, '\'', 4, 64) {
        (s, e, end)
    } else {
        let end = val_token(scan, pos, 4, 64)?;
        (pos, end, end)
    };
    let p = scan.skip_space(vend_match);
    if p == vend_match {
        return None;
    }
    let p = scan.eq_ci(p, verb)?;
    let p2 = scan.skip_space(p);
    if p2 == p {
        return None;
    }
    let p = ["the", "my", "our"]
        .iter()
        .find_map(|a| scan.eq_ci(p2, a))?;
    let p2 = scan.skip_space(p);
    if p2 == p {
        return None;
    }
    let end = secret_word_at(scan, p2)?;
    let v = scan
        .slice(vstart, vend)
        .trim_end_matches(['.', ',', ';', ':', '!', '?'])
        .to_string();
    let cand = if STOP.contains(&v.to_lowercase().as_str()) || placeholderish(&v) {
        None
    } else {
        Some((
            v,
            scan.before_ctx(vstart, 64),
            scan.after_ctx(vend, 40),
            0,
            "vf5",
        ))
    };
    Some((cand, end))
}

// ------------------------------------------------------------- sql

pub(super) fn extract_sql(scan: &mut Scan) -> Vec<RawCand> {
    let mut out: Vec<RawCand> = Vec::new();
    let mut pos = 0;
    while pos < scan.len() {
        if scan.expired(pos) {
            break;
        }
        let m = (|| {
            let e = scan.word_at(pos, "identified")?;
            let p = scan.skip_space(e);
            if p == e {
                return None;
            }
            // (?:with\s+\S+\s+)?by\s+
            let mut by_ends = Vec::new();
            if let Some(w) = scan.eq_ci(p, "with") {
                let q = scan.skip_space(w);
                if q > w {
                    let mut r = q;
                    while scan.get(r).is_some_and(|c| !c.is_whitespace()) {
                        r += 1;
                    }
                    let q2 = scan.skip_space(r);
                    if q2 > r {
                        if let Some(b) = scan.eq_ci(q2, "by") {
                            by_ends.push(b);
                        }
                    }
                }
            }
            if let Some(b) = scan.eq_ci(p, "by") {
                by_ends.push(b);
            }
            for b in by_ends {
                let q = scan.skip_space(b);
                if q == b {
                    continue;
                }
                // (?:password\s+)? value
                let mut starts = Vec::new();
                if let Some(pw) = scan.eq_ci(q, "password") {
                    let q2 = scan.skip_space(pw);
                    if q2 > pw {
                        starts.push((q2, true));
                    }
                }
                starts.push((q, false));
                for (vpos, has_pw) in starts {
                    let val = if let Some((s, e2, end)) = quoted(scan, vpos, '\'', 4, 128) {
                        Some((s, e2, end))
                    } else if let Some((s, e2, end)) = quoted(scan, vpos, '"', 4, 128) {
                        Some((s, e2, end))
                    } else if scan.get(vpos) == Some('$') {
                        // \$[A-Za-z_][A-Za-z0-9_]* | \$\{[^}]+\}
                        if scan.get(vpos + 1) == Some('{') {
                            let mut e2 = vpos + 2;
                            while scan.get(e2).is_some_and(|c| c != '}') {
                                e2 += 1;
                            }
                            if scan.get(e2) == Some('}') && e2 > vpos + 2 {
                                Some((vpos, e2 + 1, e2 + 1))
                            } else {
                                None
                            }
                        } else {
                            let e2 = token_run(scan, vpos + 1, 1, 128, |c| {
                                c.is_ascii_alphanumeric() || c == '_'
                            })?;
                            if scan.chars[vpos + 1].is_ascii_alphabetic()
                                || scan.chars[vpos + 1] == '_'
                            {
                                Some((vpos, e2, e2))
                            } else {
                                None
                            }
                        }
                    } else if scan.get(vpos) == Some(':') {
                        let e2 = token_run(scan, vpos + 1, 1, 128, |c| {
                            c.is_ascii_alphanumeric() || c == '_'
                        })?;
                        if scan.chars[vpos + 1].is_ascii_alphabetic() || scan.chars[vpos + 1] == '_'
                        {
                            Some((vpos, e2, e2))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some((s, e2, end)) = val {
                        let v = scan.slice(s, e2);
                        // Python is_hash also checks 'by password' in
                        // the whole match text (case-insens).
                        let is_hash = has_pw || scan.lower_slice(pos, end).contains("by password");
                        let before = format!(
                            "{}{}",
                            scan.before_ctx(pos, 64),
                            if is_hash {
                                "identified by password "
                            } else {
                                "identified by "
                            }
                        );
                        return Some((Some((v, before, scan.after_ctx(end, 40), 0, "sql")), end));
                    }
                }
            }
            None
        })();
        match m {
            Some((cand, end)) => {
                if let Some(c) = cand {
                    out.push(c);
                }
                pos = end.max(pos + 1);
            }
            None => pos += 1,
        }
    }
    out.truncate(8);
    out
}

// ------------------------------------------------------------- fallback

pub(super) fn extract_fallback_url(scan: &mut Scan) -> Vec<RawCand> {
    let mut out: Vec<RawCand> = Vec::new();
    // 1) label [^\n]{0,80}? (?:\|\||:-|:=|,\s*) \s* ["']? value
    let mut pos = 0;
    while pos < scan.len() {
        if scan.expired(pos) {
            break;
        }
        let m = (|| {
            let lend = secret_word_at_noboundary(scan, pos)
                .or_else(|| ["passwd", "pwd"].iter().find_map(|w| scan.eq_ci(pos, w)))?;
            // lazy gap: shortest first
            for gap in 0..=80usize {
                let g = lend + gap;
                if g > scan.len() {
                    break;
                }
                if scan.chars[lend..g].contains(&'\n') {
                    break;
                }
                for sep in ["||", ":-", ":="] {
                    if let Some(se) = scan.eq_ci(g, sep) {
                        if let Some(r) = fallback_value(scan, se) {
                            return Some(r);
                        }
                    }
                }
                if scan.get(g) == Some(',') {
                    // ,\s* then \s* ["']? value
                    if let Some(r) = fallback_value(scan, g + 1) {
                        return Some(r);
                    }
                }
            }
            None
        })();
        match m {
            Some((cand, end)) => {
                if let Some(c) = cand {
                    out.push(c);
                }
                pos = end.max(pos + 1);
            }
            None => pos += 1,
        }
    }
    // 2) URL userinfo password
    let mut pos = 0;
    while pos < scan.len() {
        if scan.expired(pos) {
            break;
        }
        let m = (|| {
            let e = scan
                .eq_ci(pos, "https://")
                .or_else(|| scan.eq_ci(pos, "http://"))?;
            // [^/\s:@]+ : ([^/\s:@]{4,64}) @
            let user_end = token_run(scan, e, 1, 256, |c| {
                !matches!(c, '/' | ':' | '@') && !c.is_whitespace()
            })?;
            if scan.get(user_end) != Some(':') {
                return None;
            }
            let vpos = user_end + 1;
            let vend = token_run(scan, vpos, 4, 64, |c| {
                !matches!(c, '/' | ':' | '@') && !c.is_whitespace()
            })?;
            if scan.get(vend) != Some('@') {
                return None;
            }
            let v = scan.slice(vpos, vend);
            let cand = if !is_reference(&v, "") && !placeholderish(&v) {
                Some((v, scan.before_ctx(vpos, 64), "@".to_string(), 0, "url-cred"))
            } else {
                None
            };
            Some((cand, vend + 1))
        })();
        match m {
            Some((cand, end)) => {
                if let Some(c) = cand {
                    out.push(c);
                }
                pos = end.max(pos + 1);
            }
            None => pos += 1,
        }
    }
    // 3) secret query params (true context, reference/placeholder filter)
    query_union(scan, &mut out);
    // 4) known-prefix concatenation tail
    let mut pos = 0;
    while pos < scan.len() {
        if scan.expired(pos) {
            break;
        }
        let m = (|| {
            if !matches!(scan.get(pos), Some('"' | '\'')) {
                return None;
            }
            let p = ["sk-", "ghp_", "gsk_", "sk_live_"]
                .iter()
                .find_map(|w| scan.eq_ci(pos + 1, w))?;
            // [ "']*\+ \s* ["']? value
            let mut q = p;
            while matches!(scan.get(q), Some(' ' | '"' | '\'')) {
                q += 1;
            }
            if scan.get(q) != Some('+') {
                return None;
            }
            let q = scan.skip_space(q + 1);
            let vpos = if matches!(scan.get(q), Some('"' | '\'')) {
                q + 1
            } else {
                q
            };
            let vend = token_run(scan, vpos, 6, 64, |c| {
                c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
            })?;
            Some((
                Some((
                    scan.slice(vpos, vend),
                    scan.before_ctx(vpos, 64),
                    String::new(),
                    0,
                    "concat-tail",
                )),
                vend,
            ))
        })();
        match m {
            Some((cand, end)) => {
                if let Some(c) = cand {
                    out.push(c);
                }
                pos = end.max(pos + 1);
            }
            None => pos += 1,
        }
    }
    out.truncate(16);
    out
}

fn fallback_value(scan: &Scan, sep_end: usize) -> Option<(Option<RawCand>, usize)> {
    let p = scan.skip_space(sep_end);
    let vpos = if matches!(scan.get(p), Some('"' | '\'')) {
        p + 1
    } else {
        p
    };
    if !scan.get(vpos).is_some_and(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let vend = token_run(scan, vpos, 6, 65, |c| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                '!' | '@' | '#' | '$' | '%' | '^' | '&' | '*' | '_' | '-' | '.'
            )
    })?;
    // group is [A-Za-z0-9][...]{5,64}: total 6..=65
    let v = scan
        .slice(vpos, vend)
        .trim_end_matches(['.', ',', ';', ':', '!', '?', '"', ')', '}', ']'])
        .to_string();
    let cand = if !placeholderish(&v)
        && !(v.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            && v.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
    {
        Some((
            v,
            scan.before_ctx(vpos, 64),
            scan.after_ctx(vend, 40),
            0,
            "fallback",
        ))
    } else {
        None
    };
    Some((cand, vend))
}

fn query_union(scan: &mut Scan, out: &mut Vec<RawCand>) {
    // [?&](api[_-]?key|access[_-]?token|auth[_-]?token|token|secret|
    //       password|passwd|pwd|key|signature|sig)=([^&\s"'<>]{4,128})
    let mut pos = 0;
    while pos < scan.len() {
        if scan.expired(pos) {
            return;
        }
        let m = (|| {
            if !matches!(scan.get(pos), Some('?' | '&')) {
                return None;
            }
            let nend = query_name_at(scan, pos + 1)?;
            if scan.get(nend) != Some('=') {
                return None;
            }
            let vpos = nend + 1;
            let vend = token_run(scan, vpos, 4, 128, |c| {
                c != '&' && !c.is_whitespace() && !matches!(c, '"' | '\'' | '<' | '>')
            })?;
            let v = scan.slice(vpos, vend);
            let cand = if !is_reference(&v, "") && !placeholderish(&v) {
                Some((v, scan.before_ctx(vpos, 64), String::new(), 0, "url-query"))
            } else {
                None
            };
            Some((cand, vend))
        })();
        match m {
            Some((cand, end)) => {
                if let Some(c) = cand {
                    out.push(c);
                }
                pos = end.max(pos + 1);
            }
            None => pos += 1,
        }
    }
}

fn query_name_at(scan: &Scan, pos: usize) -> Option<usize> {
    // alternatives in regex order
    for (a, b) in [
        ("api", Some("key")),
        ("access", Some("token")),
        ("auth", Some("token")),
    ] {
        if let Some(e) = scan.eq_ci(pos, a) {
            let mut p = e;
            if matches!(scan.get(p), Some('_' | '-')) {
                p += 1;
            }
            if let Some(e2) = scan.eq_ci(p, b.unwrap()) {
                return Some(e2);
            }
            // optional separator absent also tried by regex via p=e
            if p != e {
                if let Some(e2) = scan.eq_ci(e, b.unwrap()) {
                    return Some(e2);
                }
            }
        }
    }
    for w in [
        "token",
        "secret",
        "password",
        "passwd",
        "pwd",
        "key",
        "signature",
        "sig",
    ] {
        if let Some(e) = scan.eq_ci(pos, w) {
            return Some(e);
        }
    }
    None
}
