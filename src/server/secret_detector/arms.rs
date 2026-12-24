//! Decision arms + decide7 composition (S1c). Port of the
//! confirmed harness7 stack, in order:
//!   V hard-protect (harness2 `hard_protect`)
//!   baseline = F2 shell (S1b `decide_f2_at` over shell signals),
//!     with Porig prose support (harness3) at NN >= 0.10
//!   support arms SQLH / QUERY / VF (harness5) at NN >= 0.10,
//!     only when not shell-vetoed
//!   vetoes HASHV (harness6, SQL-scoped hash) and NEG2+contractions
//!     (harness5 NEG_BEFORE/AFTER over spans7 occurrences)
//! `vf5`-source candidates are invisible to the baseline (harness5)
//! but the SQLH/QUERY/VF arms can still flag them, as in Python.
//!
//! Span trust (PLAN logician fixes): support arms read exact
//! occurrences only; recovered occurrences are veto-only
//! (HASHV/NEG2); unlocated or occurrence-truncated candidates
//! abstain from every-occurrence vetoes. Occurrence identity is
//! (span, value): one affirmed occurrence defeats NEG2/HASHV.
//! Fail-open: missing/non-finite NN score accepts nothing here and
//! never rejects the request; the caller keeps exact-match masking.

use super::model::{decide_f2_at, F2Outcome, F2Signals};
use super::shell::{classify, ShellSignals};
use super::spans::{contexts, SpanKind, SpanRecord};
use super::union::{is_reference, placeholderish};
use super::Candidate;

pub const SUPPORT_TIER: f32 = 0.10;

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

const LABELWORDS: &[&str] = &[
    "api",
    "key",
    "keys",
    "token",
    "tokens",
    "secret",
    "secrets",
    "password",
    "passwd",
    "pwd",
    "auth",
    "client",
    "id",
    "access",
    "refresh",
    "private",
    "public",
    "signing",
    "encryption",
    "master",
    "credential",
    "credentials",
    "bearer",
    "session",
    "cookie",
    "user",
    "username",
    "account",
    "service",
    "deploy",
    "prod",
    "production",
    "test",
    "dev",
    "staging",
    "aws",
    "gcp",
    "azure",
    "github",
    "slack",
    "bot",
    "app",
    "webhook",
    "vault",
    "salt",
    "nonce",
    "seed",
    "otp",
    "code",
    "pin",
    "wifi",
    "psk",
    "dsn",
    "url",
    "name",
    "type",
    "field",
    "value",
    "hash",
    "digest",
    "checksum",
    "fingerprint",
];

const SECRET_Q: &[&str] = &[
    "token",
    "api_key",
    "apikey",
    "key",
    "secret",
    "password",
    "passwd",
    "pwd",
    "auth",
    "access_token",
    "auth_token",
    "signature",
    "sig",
    "credential",
];

const HASH_PREFIX: &[&str] = &["$2a$", "$2b$", "$2y$", "$argon2", "$1$", "$5$", "$6$"];

/// Python `_strip`: whitespace, quotes, trailing `.,;:`, quotes.
pub(super) fn strip(v: &str) -> &str {
    v.trim()
        .trim_matches(['`', '"', '\''])
        .trim_end_matches(['.', ',', ';', ':'])
        .trim_matches(['`', '"', '\''])
}

fn label_name(v: &str) -> bool {
    let v = strip(v);
    let mut chars = v.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        || !v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return false;
    }
    let segs: Vec<String> = v
        .split('_')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase())
        .collect();
    segs.len() >= 2 && segs.iter().all(|s| LABELWORDS.contains(&s.as_str()))
}

/// harness2 `plain_url`: http(s) URL with no literal secret part.
/// The scheme match is ASCII case-insensitive on `v` itself:
/// indexing `v` by a lowercased copy's length panics when a
/// multi-byte char's lowercase form changes byte length
/// (U+0130 expands, U+212A shrinks).
fn plain_url(cand: &str) -> bool {
    let v = strip(cand);
    let rest = if v
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        &v[8..]
    } else if v
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        &v[7..]
    } else {
        return false;
    };
    // host = [^/\s?#]+, rest = [^\s#]*
    let host_end = rest
        .find(|c: char| c == '/' || c.is_whitespace() || c == '?' || c == '#')
        .unwrap_or(rest.len());
    if host_end == 0 {
        return false;
    }
    let (host, tail) = rest.split_at(host_end);
    let tail = tail.split('#').next().unwrap_or("");
    if let Some(at) = host.rfind('@') {
        let userinfo = &host[..at];
        if let Some(colon) = userinfo.find(':') {
            let pw = &userinfo[colon + 1..];
            if !pw.is_empty() && !is_reference(pw, "") && !placeholderish(pw) {
                return false;
            }
        }
    }
    if let Some(q) = tail.find('?') {
        for pair in tail[q + 1..].split('&') {
            if let Some(eq) = pair.find('=') {
                let (k, val) = pair.split_at(eq);
                let val = &val[1..];
                if SECRET_Q.contains(&k.to_lowercase().as_str())
                    && !val.is_empty()
                    && !is_reference(val, "")
                    && !placeholderish(val)
                {
                    return false;
                }
            }
        }
    }
    true
}

/// V hard-protect (harness2): references, placeholders/label names,
/// plain URLs, SQL `identified by password` hash position, and
/// password-hash formats are never flagged. Returns the reason.
pub fn hard_protect(value: &str, before: &str, _after: &str) -> Option<&'static str> {
    if is_reference(value, before) {
        return Some("reference");
    }
    if placeholderish(value) || label_name(value) {
        return Some("placeholder");
    }
    if plain_url(value) {
        return Some("plain-url");
    }
    if sql_hash_position(&tail_chars(before, 80)) {
        return Some("sql-hash");
    }
    if HASH_PREFIX.iter().any(|p| value.starts_with(p)) {
        return Some("password-hash");
    }
    None
}

fn value_ok(value: &str, before: &str, minlen: usize) -> bool {
    let v = strip(value);
    let n = v.chars().count();
    if n < minlen && !(n >= 4 && before.trim_end().ends_with(['"', '\'', '`'])) {
        return false;
    }
    if STOP.contains(&v.to_lowercase().as_str()) || placeholderish(v) || label_name(v) {
        return false;
    }
    if is_reference(v, before) || plain_url(v) {
        return false;
    }
    if dotted_code(v) {
        return false;
    }
    !matches!(
        v.to_lowercase().as_str(),
        "true" | "false" | "null" | "none" | "undefined"
    )
}

fn dotted_code(v: &str) -> bool {
    // [a-z]+(\.[A-Za-z]+)+ fullmatch
    let mut parts = v.split('.');
    let Some(first) = parts.next() else {
        return false;
    };
    if first.is_empty() || !first.chars().all(|c| c.is_ascii_lowercase()) {
        return false;
    }
    let rest: Vec<&str> = parts.collect();
    !rest.is_empty()
        && rest
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphabetic()))
}

// ------------------------------------------------------------------
// Hand-rolled regex-equivalent matchers over lowercased char vecs.
// Windows are tiny (<=160 chars); enumerate starts, backtrack.
// ------------------------------------------------------------------

fn lower_chars(s: &str) -> Vec<char> {
    s.chars().flat_map(char::to_lowercase).collect()
}

fn tail_chars(s: &str, n: usize) -> Vec<char> {
    let all = lower_chars(s);
    all[all.len().saturating_sub(n)..].to_vec()
}

fn head_chars(s: &str, n: usize) -> Vec<char> {
    lower_chars(s).into_iter().take(n).collect()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn boundary_before(cs: &[char], i: usize) -> bool {
    i == 0 || !is_word(cs[i - 1])
}

fn boundary_after(cs: &[char], i: usize) -> bool {
    i >= cs.len() || !is_word(cs[i])
}

fn word_at(cs: &[char], i: usize, w: &str) -> Option<usize> {
    let wc: Vec<char> = w.chars().collect();
    if i + wc.len() <= cs.len() && cs[i..i + wc.len()] == wc[..] {
        Some(i + wc.len())
    } else {
        None
    }
}

fn skip_ws(cs: &[char], mut i: usize) -> usize {
    while i < cs.len() && cs[i].is_whitespace() {
        i += 1;
    }
    i
}

/// `\s+` then word; returns end.
fn ws_word(cs: &[char], i: usize, w: &str) -> Option<usize> {
    let j = skip_ws(cs, i);
    if j == i {
        return None;
    }
    word_at(cs, j, w)
}

/// SECRET_WORD ends at `i` (alternation order as Python; caller
/// tries each end). `credential` optional (PROSE_AFTER excludes it).
fn secret_word_ends(cs: &[char], i: usize, credential: bool) -> Vec<usize> {
    let mut out = Vec::new();
    for w in ["password", "passphrase", "passcode"] {
        if let Some(e) = word_at(cs, i, w) {
            out.push(e);
        }
    }
    if let Some(e) = word_at(cs, i, "api") {
        let mut p = e;
        if matches!(cs.get(p), Some(' ' | '_' | '-')) {
            p += 1;
        }
        if let Some(e2) = word_at(cs, p, "key") {
            out.push(e2);
        }
    }
    for w in ["token", "secret"] {
        if let Some(e) = word_at(cs, i, w) {
            out.push(e);
        }
    }
    if credential {
        if let Some(e) = word_at(cs, i, "credential") {
            out.push(e);
        }
    }
    out
}

/// Optional `(?:\s+for\s+(?:the\s+|my\s+|our\s+)?[\w-]{1,20}
/// (?:\s+[\w-]{1,20}){0,3})?` — all reachable ends, longest first,
/// plus the no-for-phrase end last (regex greedy order).
fn for_phrase_ends(cs: &[char], i: usize) -> Vec<usize> {
    let mut ends = Vec::new();
    if let Some(p) = ws_word(cs, i, "for") {
        let q = skip_ws(cs, p);
        if q > p {
            let mut starts = vec![q];
            for art in ["the", "my", "our"] {
                if let Some(e) = word_at(cs, q, art) {
                    let after = skip_ws(cs, e);
                    if after > e {
                        starts.insert(0, after);
                    }
                }
            }
            for start in starts {
                let mut p = start;
                for words in 0..4 {
                    let wstart = p;
                    while p < cs.len() && p - wstart < 20 && (is_word(cs[p]) || cs[p] == '-') {
                        p += 1;
                    }
                    if p == wstart {
                        break;
                    }
                    ends.push(p);
                    if words == 3 {
                        break;
                    }
                    let q = skip_ws(cs, p);
                    if q == p {
                        break;
                    }
                    p = q;
                }
            }
        }
    }
    ends.sort_unstable_by(|a, b| b.cmp(a));
    ends.dedup();
    ends.push(i);
    ends
}

/// Tail matcher: SECRET for-phrase? `\s+(?:is|equals)\s*["'`]?$`
/// (PROSE_BEFORE) — also reused with verb sets for NEG_BEFORE.
fn secret_verb_tail(cs: &[char], verbs: &[&str], tails: &[&[&str]]) -> bool {
    for i in 0..cs.len() {
        if !boundary_before(cs, i) {
            continue;
        }
        for send in secret_word_ends(cs, i, true) {
            for fend in for_phrase_ends(cs, send) {
                for verb in verbs {
                    let Some(mut p) = ws_word(cs, fend, verb) else {
                        continue;
                    };
                    // verb alternatives may need word boundary when a
                    // tail phrase follows (handled by \s+ there);
                    // bare-verb tail: \s*["'`]?$
                    for tail in tails {
                        let mut q = p;
                        let mut ok = true;
                        for w in *tail {
                            match ws_word(cs, q, w) {
                                Some(e) => q = e,
                                None => {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        if ok {
                            p = q;
                            let r = skip_ws(cs, p);
                            let r = if matches!(cs.get(r), Some('"' | '\'' | '`')) {
                                r + 1
                            } else {
                                r
                            };
                            if r == cs.len() {
                                return true;
                            }
                        }
                    }
                }
            }
        }
    }
    false
}

fn prose_before(before_tail128: &[char]) -> bool {
    secret_verb_tail(before_tail128, &["is", "equals"], &[&[]])
}

/// `^["'`]?\s+(?:is|as)\s+(?:the|my|our)\s+SECRET\b` (PROSE_AFTER,
/// no credential) / VF_AFTER (with credential, verbs is|as).
fn after_secret(after_head64: &[char], credential: bool) -> bool {
    let cs = after_head64;
    let mut i = 0;
    if matches!(cs.get(i), Some('"' | '\'' | '`')) {
        i += 1;
    }
    for verb in ["is", "as"] {
        let Some(p) = ws_word(cs, i, verb) else {
            continue;
        };
        for art in ["the", "my", "our"] {
            let Some(p) = ws_word(cs, p, art) else {
                continue;
            };
            let q = skip_ws(cs, p);
            if q == p {
                continue;
            }
            for e in secret_word_ends(cs, q, credential) {
                if boundary_after(cs, e) {
                    return true;
                }
            }
        }
    }
    false
}

/// `\bidentified\s+(?:with\s+\S+\s+)?by...` shared head; returns
/// positions just after `by`.
fn identified_by_ends(cs: &[char]) -> Vec<usize> {
    let mut out = Vec::new();
    for i in 0..cs.len() {
        if !boundary_before(cs, i) {
            continue;
        }
        let Some(p) = word_at(cs, i, "identified") else {
            continue;
        };
        // with \S+ variant first (regex greedy), then plain
        let mut starts = Vec::new();
        if let Some(w) = ws_word(cs, p, "with") {
            let q = skip_ws(cs, w);
            if q > w {
                let mut r = q;
                while r < cs.len() && !cs[r].is_whitespace() {
                    r += 1;
                }
                if r > q {
                    starts.push(r);
                }
            }
        }
        starts.push(p);
        for s in starts {
            if let Some(e) = ws_word(cs, s, "by") {
                out.push(e);
            }
        }
    }
    out
}

/// SQL_BEFORE: `...by\s*['"]?$`
fn sql_before(tail128: &[char]) -> bool {
    identified_by_ends(tail128).into_iter().any(|e| {
        let r = skip_ws(tail128, e);
        r == tail128.len() || (matches!(tail128.get(r), Some('\'' | '"')) && r + 1 == tail128.len())
    })
}

/// SQL_POS: `...by\s+(?:password\s+)?['"]?$`
fn sql_pos(tail128: &[char]) -> bool {
    identified_by_ends(tail128).into_iter().any(|e| {
        let q = skip_ws(tail128, e);
        if q == e {
            return false;
        }
        let mut ends = vec![q];
        if let Some(p) = word_at(tail128, q, "password") {
            let r = skip_ws(tail128, p);
            if r > p {
                ends.insert(0, r);
            }
        }
        ends.into_iter().any(|r| {
            r == tail128.len()
                || (matches!(tail128.get(r), Some('\'' | '"')) && r + 1 == tail128.len())
        })
    })
}

/// hard_protect SQL hash: `identified\s+by\s+password\s*['"]?$`
fn sql_hash_position(tail80: &[char]) -> bool {
    for i in 0..tail80.len() {
        if !boundary_before(tail80, i) {
            continue;
        }
        let Some(p) = word_at(tail80, i, "identified") else {
            continue;
        };
        let Some(p) = ws_word(tail80, p, "by") else {
            continue;
        };
        let Some(p) = ws_word(tail80, p, "password") else {
            continue;
        };
        let r = skip_ws(tail80, p);
        if r == tail80.len() || (matches!(tail80.get(r), Some('\'' | '"')) && r + 1 == tail80.len())
        {
            return true;
        }
    }
    false
}

/// NEG_BEFORE (harness5, contractions included).
fn neg_before(tail128: &[char]) -> bool {
    // SECRET for-phrase? \s+(is|was)\s+(not|never|no longer)\s*["'`]?$
    if secret_verb_tail(
        tail128,
        &["is", "was"],
        &[&["not"], &["never"], &["no", "longer"]],
    ) {
        return true;
    }
    // SECRET \s+(isn't|wasn't)\s*["'`]?$
    if secret_verb_tail(tail128, &["isn't", "wasn't"], &[&[]]) {
        return true;
    }
    for i in 0..tail128.len() {
        if !boundary_before(tail128, i) {
            continue;
        }
        // not (my|the|our) SECRET \s*[:=]?\s*["'`]?$
        if let Some(p) = word_at(tail128, i, "not") {
            for art in ["my", "the", "our"] {
                let Some(p) = ws_word(tail128, p, art) else {
                    continue;
                };
                let q = skip_ws(tail128, p);
                if q == p {
                    continue;
                }
                for e in secret_word_ends(tail128, q, true) {
                    let mut r = skip_ws(tail128, e);
                    if matches!(tail128.get(r), Some(':' | '=')) {
                        r += 1;
                    }
                    let r = skip_ws(tail128, r);
                    let r = if matches!(tail128.get(r), Some('"' | '\'' | '`')) {
                        r + 1
                    } else {
                        r
                    };
                    if r == tail128.len() {
                        return true;
                    }
                }
            }
        }
        // (don't|do not|never) use \s*["'`]?$
        for phrase in [&["don't"][..], &["do", "not"][..], &["never"][..]] {
            let mut p = i;
            let mut ok = true;
            for (k, w) in phrase.iter().enumerate() {
                let next = if k == 0 {
                    word_at(tail128, p, w)
                } else {
                    ws_word(tail128, p, w)
                };
                match next {
                    Some(e) => p = e,
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                if let Some(p) = ws_word(tail128, p, "use") {
                    let r = skip_ws(tail128, p);
                    let r = if matches!(tail128.get(r), Some('"' | '\'' | '`')) {
                        r + 1
                    } else {
                        r
                    };
                    if r == tail128.len() {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// NEG_AFTER: `^["'`]?\s+(is|was)\s+(not|never|no longer)\s+
/// (the|my|our)\s+SECRET\b` or contraction form.
fn neg_after(head64: &[char]) -> bool {
    let cs = head64;
    let mut i = 0;
    if matches!(cs.get(i), Some('"' | '\'' | '`')) {
        i += 1;
    }
    // (end, contraction?) — is/was require a negation phrase,
    // isn't/wasn't carry it themselves.
    let verb_ends: Vec<(usize, bool)> = ["is", "was", "isn't", "wasn't"]
        .iter()
        .filter_map(|v| ws_word(cs, i, v).map(|e| (e, v.contains('\''))))
        .collect();
    for (p, contraction) in verb_ends {
        let mut starts = if contraction { vec![p] } else { Vec::new() };
        for phrase in [&["not"][..], &["never"][..], &["no", "longer"][..]] {
            let mut q = p;
            let mut ok = true;
            for w in phrase {
                match ws_word(cs, q, w) {
                    Some(e) => q = e,
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                starts.push(q);
            }
        }
        for s in starts {
            for art in ["the", "my", "our"] {
                let Some(p) = ws_word(cs, s, art) else {
                    continue;
                };
                let q = skip_ws(cs, p);
                if q == p {
                    continue;
                }
                for e in secret_word_ends(cs, q, true) {
                    if boundary_after(cs, e) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// NEG3 (harness3): search, not anchored.
fn neg3(cs: &[char]) -> bool {
    for i in 0..cs.len() {
        if !boundary_before(cs, i) {
            continue;
        }
        for verb in ["is", "was", "are", "were"] {
            if let Some(p) = word_at(cs, i, verb) {
                if !boundary_after(cs, p) {
                    continue;
                }
                for phrase in [&["not"][..], &["never"][..], &["no", "longer"][..]] {
                    let mut q = p;
                    let mut ok = true;
                    for w in phrase {
                        match ws_word(cs, q, w) {
                            Some(e) => q = e,
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok && boundary_after(cs, q) {
                        return true;
                    }
                }
            }
        }
        for send in secret_word_ends(cs, i, true) {
            if !boundary_after(cs, send) {
                continue;
            }
            // [^.\n]{0,40}\b(required|expired|...)\b
            let limit = (send + 40).min(cs.len());
            let mut j = send;
            while j <= limit {
                if j > send && (cs[j - 1] == '.' || cs[j - 1] == '\n') {
                    break;
                }
                if boundary_before(cs, j) {
                    for w in [
                        "required", "expired", "reset", "missing", "invalid", "unset", "changed",
                        "rotated",
                    ] {
                        if let Some(e) = word_at(cs, j, w) {
                            if boundary_after(cs, e) {
                                return true;
                            }
                        }
                    }
                }
                j += 1;
            }
        }
    }
    false
}

// ------------------------------------------------------------------
// Support arms. Exact occurrences only; recovered/unlocated abstain.
// ------------------------------------------------------------------

fn exact_contexts(cand: &Candidate, original: &str) -> Vec<(String, String, String)> {
    if cand.span.kind != SpanKind::Exact {
        return Vec::new();
    }
    contexts(&cand.span, original, 160, 80)
}

/// Porig (harness3 `_prose_original`): first prose-matching exact
/// occurrence decides, including its NEG/value checks.
fn porig_support(cand: &Candidate, original: &str) -> bool {
    if cand.value.chars().count() > 512 {
        return false;
    }
    for (before, _val, after) in exact_contexts(cand, original) {
        let tail = tail_chars(&before, 128);
        let head = head_chars(&after, 64);
        if prose_before(&tail) || after_secret(&head, false) {
            if neg3(&tail) || neg3(&head) {
                return false;
            }
            let val = strip(&cand.value);
            if STOP.contains(&val.to_lowercase().as_str()) || placeholderish(val) {
                return false;
            }
            if is_reference(val, &before) || plain_url(val) {
                return false;
            }
            return value_ok(&cand.value, &before, 4)
                && (val.chars().count() >= 6
                    || val
                        .chars()
                        .any(|c| c.is_ascii_digit() || !c.is_alphabetic())
                    || before.trim_end().ends_with(['"', '\'', '`']));
        }
    }
    false
}

fn hash_shaped(v: &str) -> bool {
    let v = strip(v);
    if HASH_PREFIX.iter().any(|p| v.starts_with(p)) {
        return true;
    }
    if v.len() == 41 && v.starts_with('*') && v[1..].chars().all(|c| c.is_ascii_hexdigit()) {
        return true;
    }
    v.chars().count() >= 32 && v.chars().all(|c| c.is_ascii_hexdigit())
}

/// SQLH (harness5): SQL position in candidate before-context,
/// value ok, not hash-shaped.
fn sqlh_support(cand: &Candidate) -> bool {
    sql_before(&tail_chars(&cand.before, 128))
        && value_ok(&cand.value, &cand.before, 4)
        && !hash_shaped(&cand.value)
}

/// QUERY (harness5): secret-named query parameter in the original
/// whose value equals the stripped candidate.
fn query_support(cand: &Candidate, original: &str) -> bool {
    let val = strip(&cand.value);
    // Byte scan: the pattern is ASCII; 32768-char cap approximated
    // by the caller's bounded text (detect path) — parity callers
    // pass bounded originals too. Value charset excludes the
    // delimiters, so byte and char scans agree on match spans.
    let text = original.as_bytes();
    let limit = text.len().min(32_768 * 4);
    let mut i = 0;
    while i < limit {
        let m = (|| {
            if !matches!(text[i], b'?' | b'&') {
                return None;
            }
            let ns = i + 1;
            if ns >= limit || !(text[ns].is_ascii_alphabetic() || text[ns] == b'_') {
                return None;
            }
            let mut ne = ns + 1;
            while ne < limit
                && (text[ne].is_ascii_alphanumeric() || matches!(text[ne], b'_' | b'-'))
            {
                ne += 1;
            }
            if text.get(ne) != Some(&b'=') {
                return None;
            }
            let vs = ne + 1;
            let mut ve = vs;
            while ve < limit
                && ve - vs < 128
                && !matches!(text[ve], b'&' | b'"' | b'\'' | b'<' | b'>' | b'#')
                && !text[ve].is_ascii_whitespace()
            {
                ve += 1;
            }
            if ve - vs < 4 {
                return None;
            }
            Some((ns, ne, vs, ve))
        })();
        match m {
            Some((ns, ne, vs, ve)) => {
                let name = String::from_utf8_lossy(&text[ns..ne]).to_lowercase();
                let qval = String::from_utf8_lossy(&text[vs..ve]);
                if SECRET_Q.contains(&name.as_str()) && strip(&qval) == val {
                    return value_ok(&cand.value, &cand.before, 4);
                }
                i = ve;
            }
            None => i += 1,
        }
    }
    false
}

/// Exact-occurrence negation (harness5 `negated`), for VF.
fn negated_exact(cand: &Candidate, original: &str) -> bool {
    let ctx = exact_contexts(cand, original);
    !ctx.is_empty()
        && !cand.span.truncated
        && ctx
            .iter()
            .all(|(b, _v, a)| neg_before(&tail_chars(b, 128)) || neg_after(&head_chars(a, 64)))
}

/// VF (harness5 `vf_support`): value-first prose, exact occurrence.
fn vf_support(cand: &Candidate, original: &str) -> bool {
    let val = strip(&cand.value);
    if STOP.contains(&val.to_lowercase().as_str()) || placeholderish(val) {
        return false;
    }
    if is_reference(val, "") || plain_url(val) {
        return false;
    }
    let negated = negated_exact(cand, original);
    for (before, _v, after) in exact_contexts(cand, original) {
        let tail = tail_chars(&before, 128);
        let head = head_chars(&after, 64);
        if after_secret(&head, true) && !negated {
            if neg3(&tail) || neg3(&head) {
                continue;
            }
            if value_ok(&cand.value, &before, 4)
                && (val.chars().count() >= 6
                    || val
                        .chars()
                        .any(|c| c.is_ascii_digit() || !c.is_alphabetic())
                    || before.trim_end().ends_with(['"', '\'', '`']))
            {
                return true;
            }
        }
    }
    false
}

// ------------------------------------------------------------------
// Vetoes: every occurrence (exact or recovered), abstain otherwise.
// ------------------------------------------------------------------

fn veto_contexts(cand: &Candidate, original: &str) -> Option<Vec<(String, String, String)>> {
    if cand.span.kind == SpanKind::Unlocated
        || cand.span.occurrences.is_empty()
        || cand.span.truncated
    {
        return None;
    }
    Some(contexts(&cand.span, original, 160, 80))
}

fn hash_veto_value(v: &str) -> bool {
    let v = strip(v);
    if HASH_PREFIX.iter().any(|p| v.starts_with(p)) {
        return true;
    }
    if v.len() == 41 && v.starts_with('*') && v[1..].chars().all(|c| c.is_ascii_hexdigit()) {
        return true;
    }
    // hex40+ deliberately narrower than hash_shaped's hex32+
    v.chars().count() >= 40 && v.chars().all(|c| c.is_ascii_hexdigit())
}

/// HASHV (harness6/7): every occurrence is a hash literal in SQL
/// `identified by` position.
fn hashv(cand: &Candidate, original: &str) -> bool {
    let Some(ctx) = veto_contexts(cand, original) else {
        return false;
    };
    ctx.iter()
        .all(|(b, v, _a)| sql_pos(&tail_chars(b, 128)) && hash_veto_value(v))
}

/// NEG2 (harness7): every occurrence explicitly negated.
fn neg2(cand: &Candidate, original: &str) -> bool {
    let Some(ctx) = veto_contexts(cand, original) else {
        return false;
    };
    ctx.iter()
        .all(|(b, _v, a)| neg_before(&tail_chars(b, 128)) || neg_after(&head_chars(a, 64)))
}

// ------------------------------------------------------------------
// decide7 composition
// ------------------------------------------------------------------

/// Outcome class, kept distinct on purpose: a veto/protection is a
/// positive decision, fail-open (no usable NN score) is not, and
/// neither is "not flagged". Mapped from S1b's `F2Outcome` (see
/// [`ArmDecision::f2_outcome`]): a hard shell veto is `Vetoed`
/// even with no NN score, while a missing score with no hard veto
/// (including a rescue-eligible ID-family veto) is `FailOpen`.
/// A `vf5`-source candidate has no baseline/rescue path, so any
/// shell veto on it is `Vetoed` too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmOutcome {
    Accepted(&'static str),
    Protected(&'static str),
    Vetoed(&'static str),
    NotFlagged,
    FailOpen,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ArmDecision {
    pub accepted: bool,
    /// Which stage accepted (or vetoed/protected), for observability
    /// and parity debugging. Never contains candidate text.
    pub accepted_by: Option<&'static str>,
    pub hard_protect: Option<&'static str>,
    pub shell: ShellSignals,
    /// S1b F2 outcome for the baseline, when it was consulted:
    /// `Vetoed` = hard shell veto (never accepted, distinct from
    /// fail-open), `FailOpen` = no usable NN score and no hard
    /// veto, `Scored` = scored (an ID-family veto here is
    /// rescue-eligible at NN >= 0.90, not a hard veto). `None`
    /// when the baseline was not consulted: V hard-protected, or
    /// `vf5`-source (invisible to the baseline by design).
    pub f2_outcome: Option<F2Outcome>,
}

impl ArmDecision {
    pub fn outcome(&self, nn: Option<f32>) -> ArmOutcome {
        if let Some(p) = self.hard_protect {
            return ArmOutcome::Protected(p);
        }
        match self.accepted_by {
            Some(by) if self.accepted => ArmOutcome::Accepted(by),
            // HASHV/NEG2 every-occurrence vetoes.
            Some(by) => ArmOutcome::Vetoed(by),
            // Hard shell veto per the F2 outcome: a positive
            // reject, even when there was no NN score. Never
            // conflated with fail-open below.
            None if self.f2_outcome == Some(F2Outcome::Vetoed) => match self.shell.veto_reason {
                Some(reason) => ArmOutcome::Vetoed(reason),
                None => ArmOutcome::NotFlagged,
            },
            // `vf5`-source: baseline never consulted
            // (`f2_outcome` is `None`; hard-protect returned
            // above), and the support arms require no shell
            // veto, so any shell veto here — ID-family
            // included, there is no rescue path — is a
            // positive veto, not fail-open/not-flagged.
            None if self.f2_outcome.is_none() && self.shell.veto_reason.is_some() => {
                ArmOutcome::Vetoed(self.shell.veto_reason.expect("checked is_some"))
            }
            None if self.f2_outcome == Some(F2Outcome::FailOpen)
                || nn.is_none_or(|p| !p.is_finite() || !(0.0..=1.0).contains(&p)) =>
            {
                ArmOutcome::FailOpen
            }
            None => ArmOutcome::NotFlagged,
        }
    }
}

/// Decide one candidate at pair probability `nn` (None = model
/// unavailable/deadline: fail-open, accepts nothing).
pub fn decide7_at(cand: &Candidate, nn: Option<f32>, original: &str) -> ArmDecision {
    let shell = classify(&cand.value, &cand.before, &cand.after);
    let protected = hard_protect(&cand.value, &cand.before, &cand.after);
    if protected.is_some() {
        return ArmDecision {
            accepted: false,
            accepted_by: None,
            hard_protect: protected,
            shell,
            f2_outcome: None,
        };
    }
    // Baseline outcome first, at whatever score we have (possibly
    // none): `decide_f2_at` keeps a hard veto `Vetoed` even with
    // no score, and reports `FailOpen` only when there is no hard
    // veto and no usable score. Acceptance below still requires a
    // usable score, exactly as before. vf5-source invisible here.
    let f2 = (cand.source != "vf5").then(|| {
        decide_f2_at(
            nn,
            &cand.value,
            &cand.before,
            &cand.after,
            F2Signals {
                veto_reason: shell.veto_reason,
                override_reason: shell.override_reason,
                support: shell.support,
            },
        )
    });
    let f2_outcome = f2.map(|d| d.outcome);
    let reject = |by| ArmDecision {
        accepted: false,
        accepted_by: by,
        hard_protect: protected,
        shell,
        f2_outcome,
    };
    let Some(nn) = nn.filter(|p| p.is_finite() && (0.0..=1.0).contains(p)) else {
        return reject(None);
    };
    // Baseline: F2, then Porig.
    let mut flagged: Option<&'static str> = None;
    if let Some(f2) = f2 {
        if f2.accepted() {
            flagged = f2.accepted_by;
        } else if shell.veto_reason.is_none() && nn >= SUPPORT_TIER && porig_support(cand, original)
        {
            flagged = Some("arm:porig");
        }
    }
    // Support arms, harness5 order.
    if flagged.is_none() && shell.veto_reason.is_none() && nn >= SUPPORT_TIER {
        if sqlh_support(cand) {
            flagged = Some("arm:sqlh");
        } else if query_support(cand, original) {
            flagged = Some("arm:query");
        } else if vf_support(cand, original) {
            flagged = Some("arm:vf");
        }
    }
    if flagged.is_some() && hashv(cand, original) {
        return reject(Some("veto:hashv"));
    }
    if flagged.is_some() && neg2(cand, original) {
        return reject(Some("veto:neg2"));
    }
    ArmDecision {
        accepted: flagged.is_some(),
        accepted_by: flagged,
        hard_protect: protected,
        shell,
        f2_outcome,
    }
}

/// Span record helper for parity callers that supply raw candidates.
pub fn span_for(value: &str, original: &str) -> SpanRecord {
    super::spans::span_record(value, original, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::secret_detector::{extract_union, Budget};

    fn decide_manual(text: &str, value: &str, nn: f32) -> ArmDecision {
        let start = text.find(value).expect("value in text");
        let cand = Candidate {
            value: value.into(),
            before: text[..start].into(),
            after: text[start + value.len()..].into(),
            prio: 0,
            source: "test",
            span: span_for(value, text),
        };
        decide7_at(&cand, Some(nn), text)
    }

    fn decide_text(text: &str, value: &str, nn: f32) -> ArmDecision {
        let ex = extract_union(text, Budget::default());
        let cand = ex
            .candidates
            .iter()
            .find(|c| c.value == value)
            .unwrap_or_else(|| {
                panic!(
                    "candidate {value:?} not proposed in {text:?}: {:?}",
                    ex.candidates.iter().map(|c| &c.value).collect::<Vec<_>>()
                )
            });
        decide7_at(cand, Some(nn), text)
    }

    #[test]
    fn v_hard_protect() {
        for (text, value) in [
            ("api_key = process.env.MY_SECRET", "process.env.MY_SECRET"),
            ("api_key = your_api_key_here", "your_api_key_here"),
            (
                "see https://example.com/docs for info",
                "https://example.com/docs",
            ),
            (
                "password_hash = $2b$12$abcdefghijklmnopqrstuv",
                "$2b$12$abcdefghijklmnopqrstuv",
            ),
        ] {
            let cand = Candidate {
                value: value.into(),
                before: text[..text.find(value).unwrap()].into(),
                after: String::new(),
                prio: 0,
                source: "test",
                span: span_for(value, text),
            };
            let d = decide7_at(&cand, Some(0.99), text);
            assert!(!d.accepted, "{value} must be hard-protected: {d:?}");
            assert!(d.hard_protect.is_some(), "{value}: {d:?}");
        }
        // URL with literal password is NOT plain-url protected
        assert_eq!(
            hard_protect("https://svc:UrlPassw0rd99@db.internal/app", "", ""),
            None
        );
    }

    #[test]
    fn plain_url_unicode_lowercase_length_no_panic() {
        // Eli BLOCK #347 HIGH1: indexing `v` by the lowercased
        // copy's length underflowed when U+0130's lowercase
        // expands (i + combining dot) and sliced mid-char when
        // U+212A KELVIN SIGN shrinks to 'k'. Both are plain
        // URLs (host only, no secret part): protected, no panic.
        for cand in [
            format!("https://{}", "\u{130}".repeat(10)),
            format!("https://{}", "\u{212A}".repeat(4)),
            format!("http://{}", "\u{130}".repeat(10)),
            "HTTPS://docs.internal/guide".to_string(),
            "HtTp://docs.internal".to_string(),
        ] {
            assert_eq!(hard_protect(&cand, "", ""), Some("plain-url"), "{cand:?}");
        }
        // Secret-bearing URLs stay unprotected at any scheme case.
        assert_eq!(
            hard_protect("HTTPS://svc:UrlPassw0rd99@db.internal/app", "", ""),
            None
        );
        assert_eq!(
            hard_protect("https://db.internal/app?api_key=QueryVal12345", "", ""),
            None
        );
        // Full decide path on the repro candidate.
        let cand_text = format!("https://{}", "\u{130}".repeat(10));
        let cand = Candidate {
            value: cand_text.clone(),
            before: String::new(),
            after: String::new(),
            prio: 0,
            source: "test",
            span: span_for(&cand_text, &cand_text),
        };
        let d = decide7_at(&cand, Some(0.99), &cand_text);
        assert!(!d.accepted);
        assert_eq!(d.outcome(Some(0.99)), ArmOutcome::Protected("plain-url"));
    }

    #[test]
    fn vf5_shell_veto_outcome_is_vetoed() {
        // vf5-source: no baseline, no rescue; a shell veto is a
        // positive Vetoed outcome at any score (or none), never
        // FailOpen/NotFlagged. Bare UUID = hard shell veto;
        // client_id value = ID-family veto (rescue-eligible for
        // baseline candidates, still vetoed here).
        for (text, value) in [
            (
                "id: 550e8400-e29b-41d4-a716-446655440000",
                "550e8400-e29b-41d4-a716-446655440000",
            ),
            ("client_id = a1b2c3d4e5f6a7b8c9d0", "a1b2c3d4e5f6a7b8c9d0"),
        ] {
            let start = text.find(value).unwrap();
            let cand = Candidate {
                value: value.into(),
                before: text[..start].into(),
                after: String::new(),
                prio: 0,
                source: "vf5",
                span: span_for(value, text),
            };
            for nn in [None, Some(f32::NAN), Some(0.05), Some(0.99)] {
                let d = decide7_at(&cand, nn, text);
                assert!(!d.accepted, "{value} nn={nn:?} {d:?}");
                assert_eq!(d.f2_outcome, None, "vf5 baseline invisible");
                assert_eq!(
                    d.outcome(nn),
                    ArmOutcome::Vetoed(d.shell.veto_reason.expect("shell veto")),
                    "{value} nn={nn:?}"
                );
            }
        }
        // vf5 with no shell veto: missing score is FailOpen,
        // low score is NotFlagged (unchanged).
        let text = "use \"BlueMango77x\" as the password";
        let cand = Candidate {
            value: "BlueMango77x".into(),
            before: "use \"".into(),
            after: "\" as the password".into(),
            prio: 0,
            source: "vf5",
            span: span_for("BlueMango77x", text),
        };
        assert_eq!(
            decide7_at(&cand, None, text).outcome(None),
            ArmOutcome::FailOpen
        );
        assert_eq!(
            decide7_at(&cand, Some(0.05), text).outcome(Some(0.05)),
            ArmOutcome::NotFlagged
        );
    }

    #[test]
    fn support_arms_at_tier() {
        // Porig: prose, NN in support tier only
        let d = decide_text(
            "the wifi password is Tr0picThunder9",
            "Tr0picThunder9",
            0.20,
        );
        assert!(d.accepted, "{d:?}");
        let d = decide_text(
            "the wifi password is Tr0picThunder9",
            "Tr0picThunder9",
            0.05,
        );
        assert!(!d.accepted, "below tier: {d:?}");
        // SQLH
        let d = decide_text("IDENTIFIED BY 'SqlPassw0rd9x'", "SqlPassw0rd9x", 0.20);
        assert!(d.accepted, "{d:?}");
        // QUERY
        let d = decide_text(
            "https://db.internal/app?api_key=QueryVal12345&x=1",
            "QueryVal12345",
            0.20,
        );
        assert!(d.accepted, "{d:?}");
        // VF value-first
        let d = decide_text("use \"BlueMango77x\" as the password", "BlueMango77x", 0.20);
        assert!(d.accepted, "{d:?}");
    }

    #[test]
    fn neg2_every_occurrence_and_contractions() {
        // negated only -> vetoed even at high NN
        let d = decide_manual(
            "the password is not OldPass123x anymore",
            "OldPass123x",
            0.99,
        );
        assert!(!d.accepted, "{d:?}");
        assert_eq!(d.accepted_by, Some("veto:neg2"));
        // contraction
        let text = "the password isn't OldPass123x";
        let d = decide_manual(text, "OldPass123x", 0.99);
        assert!(!d.accepted, "contraction neg: {d:?}");
        // negated + affirmed: affirmed occurrence defeats veto
        let text = "the password is not OldPass123x anymore; \
                    the password is OldPass123x for the backup box";
        let d = decide_manual(text, "OldPass123x", 0.99);
        assert!(d.accepted, "affirmed occurrence must keep flag: {d:?}");
        // don't use
        let d = decide_manual("don't use OldPass123x", "OldPass123x", 0.99);
        assert!(!d.accepted, "{d:?}");
        // value-first negation after
        let d = decide_manual("\"OldPass123x\" is not the password", "OldPass123x", 0.99);
        assert!(!d.accepted, "{d:?}");
        let d = decide_manual("\"OldPass123x\" isn't the password", "OldPass123x", 0.99);
        assert!(!d.accepted, "{d:?}");
    }

    #[test]
    fn hashv_sql_scoped() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        // hash literal in SQL position: vetoed
        let text = format!("IDENTIFIED BY '{hash}'");
        let cand = Candidate {
            value: hash.into(),
            before: "IDENTIFIED BY '".into(),
            after: "'".into(),
            prio: 0,
            source: "sql",
            span: span_for(hash, &text),
        };
        let d = decide7_at(&cand, Some(0.99), &text);
        assert!(!d.accepted, "{d:?}");
        // same hash outside SQL position: HASHV must not fire
        // (shell may still veto bare hex; use secret ctx + high NN
        // via ID-family-free path: check hashv directly)
        let text2 = format!("api_key = {hash}");
        let cand2 = Candidate {
            span: span_for(hash, &text2),
            ..cand.clone()
        };
        assert!(!hashv(&cand2, &text2));
        // hex32 in SQL position: HASHV narrow (40+) must not veto
        let h32 = "0123456789abcdef0123456789abcdef";
        let text3 = format!("IDENTIFIED BY '{h32}'");
        let cand3 = Candidate {
            value: h32.into(),
            span: span_for(h32, &text3),
            ..cand.clone()
        };
        assert!(!hashv(&cand3, &text3));
        // unlocated abstains
        let cand4 = Candidate {
            span: span_for(hash, "nothing here"),
            ..cand.clone()
        };
        assert!(!hashv(&cand4, "nothing here"));
        assert!(!neg2(&cand4, "nothing here"));
    }

    #[test]
    fn fail_open_and_vf5_baseline() {
        let text = "the password is Alpha12345x";
        let ex = extract_union(text, Budget::default());
        let cand = ex
            .candidates
            .iter()
            .find(|c| c.value == "Alpha12345x")
            .unwrap();
        assert!(!decide7_at(cand, None, text).accepted);
        assert!(!decide7_at(cand, Some(f32::NAN), text).accepted);
        // vf5 source: baseline invisible, VF arm can still flag
        let text = "use \"BlueMango77x\" as the password";
        let mut cand = Candidate {
            value: "BlueMango77x".into(),
            before: "use \"".into(),
            after: "\" as the password".into(),
            prio: 0,
            source: "vf5",
            span: span_for("BlueMango77x", text),
        };
        let d = decide7_at(&cand, Some(0.20), text);
        assert!(d.accepted, "vf arm: {d:?}");
        // ...but at NN below tier nothing flags it
        assert!(!decide7_at(&cand, Some(0.05), text).accepted);
        cand.source = "prose2";
        assert!(decide7_at(&cand, Some(0.99), text).accepted);
    }

    #[test]
    fn outcome_veto_distinct_from_fail_open() {
        let mk = |value: &str, before: &str, text: &str| Candidate {
            value: value.into(),
            before: before.into(),
            after: String::new(),
            prio: 0,
            source: "prose2",
            span: span_for(value, text),
        };
        // Hard shell veto (bare UUID, no secret context): Vetoed
        // with no score and at a near-certain score alike — never
        // FailOpen, never accepted.
        let text = "id: 550e8400-e29b-41d4-a716-446655440000";
        let cand = mk("550e8400-e29b-41d4-a716-446655440000", "id: ", text);
        for nn in [None, Some(f32::NAN), Some(0.99)] {
            let d = decide7_at(&cand, nn, text);
            assert!(!d.accepted, "nn={nn:?} {d:?}");
            assert_eq!(d.f2_outcome, Some(F2Outcome::Vetoed), "nn={nn:?}");
            assert_eq!(
                d.outcome(nn),
                ArmOutcome::Vetoed(d.shell.veto_reason.expect("veto reason")),
                "nn={nn:?}"
            );
        }
        // No veto + no usable score: FailOpen (detector abstains).
        let text = "the password is Alpha12345x";
        let cand = mk("Alpha12345x", "the password is ", text);
        let d = decide7_at(&cand, None, text);
        assert!(!d.accepted);
        assert_eq!(d.f2_outcome, Some(F2Outcome::FailOpen));
        assert_eq!(d.outcome(None), ArmOutcome::FailOpen);
        // ID-family veto is rescue-eligible, not a hard veto:
        // no score = FailOpen, mid score = Scored/NotFlagged,
        // >= 0.90 rescues.
        let text = "client_id = a1b2c3d4e5f6a7b8c9d0";
        let cand = mk("a1b2c3d4e5f6a7b8c9d0", "client_id = ", text);
        let d = decide7_at(&cand, None, text);
        assert_eq!(d.shell.veto_reason, Some("veto:public/hash/id-label"));
        assert_eq!(d.f2_outcome, Some(F2Outcome::FailOpen));
        assert_eq!(d.outcome(None), ArmOutcome::FailOpen);
        let d = decide7_at(&cand, Some(0.50), text);
        assert!(!d.accepted);
        assert_eq!(d.f2_outcome, Some(F2Outcome::Scored));
        assert_eq!(d.outcome(Some(0.50)), ArmOutcome::NotFlagged);
        let d = decide7_at(&cand, Some(0.95), text);
        assert!(d.accepted, "id-family rescue: {d:?}");
        assert_eq!(
            d.outcome(Some(0.95)),
            ArmOutcome::Accepted("f2:id-family-rescue")
        );
    }
}
