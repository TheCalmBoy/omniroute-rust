//! Extractor v3 additions: hand-rolled port of
//! `otter6-extractor/extractor3.py` (prose_pw / labels / span_ext /
//! suppress / ctx_scope families; cjk_pw/fr_pw stay OFF per the
//! English-only standing decision, matching Python defaults).
//!
//! No regex crate: each Python pattern is a small anchored scanner
//! over a char vec, driven with `re.finditer` semantics
//! (leftmost match, non-overlapping, advance past the match even
//! when the value filter then rejects it). Greedy/lazy quantifier
//! order is mirrored where it affects which candidate is emitted;
//! exotic backtracking corners (e.g. a prose word shrinking so
//! `is` can match inside it) are not reproduced and show up, if at
//! all, as counted parity mismatches.

use std::time::Instant;

pub(super) type RawCand = (String, String, String, i64, &'static str);

pub(super) const STOPVAL: &[&str] = &[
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
    "been",
    "being",
    "with",
    "from",
    "into",
    "when",
    "what",
    "which",
    "there",
    "their",
    "about",
    "would",
    "could",
    "please",
    "thanks",
    "using",
    "used",
];

pub(super) const LABELWORDS: &[&str] = &[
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

const PWLBL: &[&str] = &[
    "password",
    "passphrase",
    "passcode",
    "passwd",
    "pwd",
    "pin",
    "pw",
];

pub(super) fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Char-indexed view of the bounded scan text.
pub(super) struct Scan {
    pub chars: Vec<char>,
    pub deadline: Option<Instant>,
    pub incomplete: bool,
    next_deadline_check: usize,
    last_pos: usize,
}

impl Scan {
    pub fn new(text: &str, deadline: Option<Instant>) -> Self {
        Scan {
            chars: text.chars().collect(),
            deadline,
            incomplete: false,
            next_deadline_check: 0,
            last_pos: 0,
        }
    }
    pub fn len(&self) -> usize {
        self.chars.len()
    }
    pub fn get(&self, i: usize) -> Option<char> {
        self.chars.get(i).copied()
    }
    pub fn slice(&self, a: usize, b: usize) -> String {
        let a = a.min(self.len());
        let b = b.min(self.len());
        if a >= b {
            return String::new();
        }
        self.chars[a..b].iter().collect()
    }
    pub fn lower_slice(&self, a: usize, b: usize) -> String {
        self.slice(a, b).to_lowercase()
    }
    /// Case-insensitive literal match at `pos` (pattern is ASCII
    /// lowercase). Returns end position.
    pub fn eq_ci(&self, pos: usize, pat: &str) -> Option<usize> {
        let mut i = pos;
        for p in pat.chars() {
            match self.get(i) {
                Some(c) if c.to_lowercase().next() == Some(p) => i += 1,
                _ => return None,
            }
        }
        Some(i)
    }
    pub fn boundary_before(&self, pos: usize) -> bool {
        pos == 0 || !is_word(self.chars[pos - 1])
    }
    pub fn boundary_after(&self, end: usize) -> bool {
        end >= self.len() || !is_word(self.chars[end])
    }
    /// `\b(pat)\b` for one literal; returns end.
    pub fn word_at(&self, pos: usize, pat: &str) -> Option<usize> {
        if !self.boundary_before(pos) {
            return None;
        }
        let end = self.eq_ci(pos, pat)?;
        if self.boundary_after(end) {
            Some(end)
        } else {
            None
        }
    }
    /// First alternative (in order) matching `\b(alt)\b` at pos.
    pub fn any_word_at(&self, pos: usize, alts: &[&'static str]) -> Option<(&'static str, usize)> {
        for alt in alts {
            if let Some(end) = self.word_at(pos, alt) {
                return Some((alt, end));
            }
        }
        None
    }
    pub fn skip_blank(&self, mut pos: usize) -> usize {
        while matches!(self.get(pos), Some(' ' | '\t')) {
            pos += 1;
        }
        pos
    }
    pub fn skip_space(&self, mut pos: usize) -> usize {
        while self.get(pos).is_some_and(char::is_whitespace) {
            pos += 1;
        }
        pos
    }
    /// Periodic deadline check for scan loops; sets `incomplete`.
    /// Checks at least every 1024 positions of forward progress:
    /// keying on `pos % 1024 == 0` alone can be skipped forever
    /// when matches jump over multiples, and a fresh scan restart
    /// (pos goes backwards) re-arms the check immediately.
    pub fn expired(&mut self, pos: usize) -> bool {
        if pos < self.last_pos {
            self.next_deadline_check = 0;
        }
        self.last_pos = pos;
        if pos >= self.next_deadline_check {
            self.next_deadline_check = pos.saturating_add(1024);
            if self.deadline.is_some_and(|d| Instant::now() >= d) {
                self.incomplete = true;
                return true;
            }
        }
        false
    }
    /// Context window: up to `n` chars ending at `end`.
    pub fn before_ctx(&self, end: usize, n: usize) -> String {
        self.slice(end.saturating_sub(n), end)
    }
    pub fn after_ctx(&self, start: usize, n: usize) -> String {
        self.slice(start, start + n)
    }
    pub fn contains_ci(&self, pat: &str) -> bool {
        (0..self.len()).any(|i| self.eq_ci(i, pat).is_some())
    }
}

/// `_VAL` = `[^\s"'`,;<>()\[\]{}|]{min,max}` greedy.
pub(super) fn val_token(scan: &Scan, pos: usize, min: usize, max: usize) -> Option<usize> {
    let mut end = pos;
    while end < scan.len() && end - pos < max {
        let c = scan.chars[end];
        if c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '`' | ',' | ';' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
            )
        {
            break;
        }
        end += 1;
    }
    if end - pos >= min {
        Some(end)
    } else {
        None
    }
}

/// `"([^"]{min,max})"` (or single-quote): content may not contain
/// the quote; length must be in range exactly. Returns
/// (content_start, content_end, match_end).
pub(super) fn quoted(
    scan: &Scan,
    pos: usize,
    quote: char,
    min: usize,
    max: usize,
) -> Option<(usize, usize, usize)> {
    if scan.get(pos) != Some(quote) {
        return None;
    }
    let mut end = pos + 1;
    while end < scan.len() && scan.chars[end] != quote {
        end += 1;
        if end - (pos + 1) > max {
            return None;
        }
    }
    if end >= scan.len() || end - (pos + 1) < min {
        return None;
    }
    Some((pos + 1, end, end + 1))
}

fn is_ref_prefix(v: &str) -> bool {
    [
        "${",
        "vault:",
        "op://",
        "env:",
        "process.env",
        "os.environ",
        "<",
        "{{",
        "$(",
    ]
    .iter()
    .any(|p| v.starts_with(p))
}

/// extractor3 `_ok_value`.
pub(super) fn ok_value(v: &str, quoted_flag: bool) -> Option<String> {
    let v = v.trim().trim_end_matches(['.', ',', ';', ':', '!', '?']);
    let n = v.chars().count();
    if !(4..=128).contains(&n) {
        return None;
    }
    if is_ref_prefix(v) || STOPVAL.contains(&v.to_lowercase().as_str()) {
        return None;
    }
    if v.starts_with(['-', '/']) || v.starts_with("./") || v.starts_with("../") {
        return None;
    }
    if !quoted_flag && n < 6 && v.chars().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    if v.contains('_')
        && v.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && v.split('_')
            .filter(|s| !s.is_empty())
            .all(|s| LABELWORDS.contains(&s.to_lowercase().as_str()))
    {
        return None;
    }
    Some(v.to_string())
}

fn has_digit_or_symbol(v: &str) -> bool {
    v.chars().any(|c| c.is_numeric() || !c.is_alphanumeric())
}

// ------------------------------------------------------------- prose_pw

/// Drive an anchored matcher with finditer semantics. The matcher
/// returns (match_end, Option<candidate>) for a regex match at
/// `pos`; scanning advances past the match either way.
fn finditer<F>(scan: &mut Scan, out: &mut Vec<RawCand>, mut try_at: F)
where
    F: FnMut(&Scan, usize) -> Option<(usize, Option<RawCand>)>,
{
    let mut pos = 0;
    while pos < scan.len() {
        if scan.expired(pos) {
            return;
        }
        match try_at(scan, pos) {
            Some((end, cand)) if end > pos => {
                if let Some(c) = cand {
                    out.push(c);
                }
                pos = end;
            }
            _ => pos += 1,
        }
    }
}

/// Value alternative shared by prose patterns:
/// `"([^"]{4,64})"|'([^']{4,64})'|(_VAL)` at pos.
/// Returns (value, quoted, match_end).
fn prose_value(scan: &Scan, pos: usize) -> Option<(String, bool, usize)> {
    if let Some((s, e, end)) = quoted(scan, pos, '"', 4, 64) {
        return Some((scan.slice(s, e), true, end));
    }
    if let Some((s, e, end)) = quoted(scan, pos, '\'', 4, 64) {
        return Some((scan.slice(s, e), true, end));
    }
    let end = val_token(scan, pos, 4, 128)?;
    Some((scan.slice(pos, end), false, end))
}

pub(super) fn prose_pw(scan: &mut Scan) -> Vec<RawCand> {
    let mut out: Vec<RawCand> = Vec::new();
    if !(0..scan.len()).any(|i| {
        scan.eq_ci(i, "pass").is_some()
            || scan.eq_ci(i, "pwd").is_some()
            || scan.eq_ci(i, "pin").is_some()
            || scan.eq_ci(i, "pw").is_some()
    }) {
        return out;
    }
    // a) label (<=5 words)? is/=/: value
    finditer(scan, &mut out, |scan, pos| {
        let (label, lend) = scan.any_word_at(pos, PWLBL)?;
        for words in 0..=5usize {
            let mut p = lend;
            let mut ok = true;
            let mut last_wstart = lend;
            for _ in 0..words {
                let start = p;
                p = scan.skip_blank(p);
                if p == start {
                    ok = false;
                    break;
                }
                let wstart = p;
                last_wstart = wstart;
                while scan
                    .get(p)
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '\'')
                {
                    p += 1;
                }
                if p == wstart {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            // Regex backtracking: the last prose word may shrink
            // so `is` matches inside it ("--pwd qiSj2ZU..." ->
            // word "q", sep "is", value "j2ZU...").
            let mut sep_candidates = vec![scan.skip_blank(p)];
            if words > 0 {
                let mut e = p;
                while e > last_wstart + 1 {
                    e -= 1;
                    if scan.eq_ci(e, "is").is_some() {
                        sep_candidates.push(e);
                    }
                }
            }
            let mut matched = None;
            for p in sep_candidates {
                let sep_end = if let Some(e) = scan.eq_ci(p, "is") {
                    e
                } else if matches!(scan.get(p), Some('=' | ':')) {
                    p + 1
                } else {
                    continue;
                };
                let vpos = scan.skip_blank(sep_end);
                if let Some((v, q, end)) = prose_value(scan, vpos) {
                    matched = Some((v, q, end));
                    break;
                }
            }
            let Some((v, q, end)) = matched else {
                continue;
            };
            let cand =
                ok_value(&v, q).map(|v| (v, format!("{label} is "), String::new(), 0, "prose-pw"));
            return Some((end, cand));
        }
        None
    });
    // b/c) "value" as/is (the|my|our)? label, not policy/field/...
    for quote in ['"', '\''] {
        finditer(scan, &mut out, |scan, pos| {
            // ([^\s"]{4,64}) inside quotes: no whitespace either.
            let (s, e, qend) = quoted(scan, pos, quote, 4, 64)?;
            if scan.chars[s..e].iter().any(|c| c.is_whitespace()) {
                return None;
            }
            let p = scan.skip_blank(qend);
            if p == qend {
                return None;
            }
            let p = scan.eq_ci(p, "as").or_else(|| scan.eq_ci(p, "is"))?;
            let p2 = scan.skip_blank(p);
            if p2 == p {
                return None;
            }
            let mut p = p2;
            for art in ["the", "my", "our"] {
                if let Some(e) = scan.eq_ci(p, art) {
                    let after = scan.skip_blank(e);
                    if after > e {
                        p = after;
                        break;
                    }
                }
            }
            let (label, lend) = scan.any_word_at(p, PWLBL)?;
            // negative lookahead [ \t]+(policy|field|manager|length|requirement)
            let after = scan.skip_blank(lend);
            if after > lend
                && ["policy", "field", "manager", "length", "requirement"]
                    .iter()
                    .any(|w| scan.eq_ci(after, w).is_some())
            {
                return None;
            }
            let v = scan.slice(s, e);
            let cand = ok_value(&v, true)
                .map(|v| (v, format!("{label} is "), String::new(), 0, "prose-pw"));
            Some((lend, cand))
        });
    }
    // d) label [^"'\n]{0,48}? "value"
    finditer(scan, &mut out, |scan, pos| {
        let (label, lend) = scan.any_word_at(pos, PWLBL)?;
        let mut p = lend;
        while p < scan.len() && p - lend <= 48 {
            match scan.chars[p] {
                '"' => {
                    let (s, e, end) = quoted(scan, p, '"', 4, 64)?;
                    let v = scan.slice(s, e);
                    let cand = ok_value(&v, true).and_then(|v| {
                        if has_digit_or_symbol(&v) || v.chars().count() >= 8 {
                            Some((v, format!("{label}: "), String::new(), 0, "prose-pw"))
                        } else {
                            None
                        }
                    });
                    return Some((end, cand));
                }
                '\'' | '\n' => return None,
                _ => p += 1,
            }
        }
        None
    });
    // e) still / you know the one / same as last time ... value,
    //    with a password label in the prior 96 chars.
    finditer(scan, &mut out, |scan, pos| {
        let ends = trigger_ends(scan, pos)?;
        for trig_end in ends {
            let mut p = scan.skip_blank(trig_end);
            if scan.get(p) == Some('(') {
                p += 1;
            }
            if let Some(vend) = val_token(scan, p, 4, 128) {
                let mut end = vend;
                if scan.get(end) == Some(')') {
                    end += 1;
                }
                let v = scan.slice(p, vend);
                let label_near = (pos.saturating_sub(96)..pos)
                    .any(|i| PWLBL.iter().any(|l| scan.eq_ci(i, l).is_some()));
                let cand = if label_near {
                    ok_value(&v, false).and_then(|v| {
                        if has_digit_or_symbol(&v) {
                            Some((v, "password is ".to_string(), String::new(), 0, "prose-pw"))
                        } else {
                            None
                        }
                    })
                } else {
                    None
                };
                return Some((end, cand));
            }
        }
        None
    });
    out.truncate(8);
    out
}

/// Trigger ends for prose pattern (e), in regex preference order
/// (lazy gap for `same as last time` => shortest first).
fn trigger_ends(scan: &Scan, pos: usize) -> Option<Vec<usize>> {
    if let Some(e) = scan.eq_ci(pos, "still") {
        return Some(vec![e]);
    }
    if let Some(e) = scan.eq_ci(pos, "you know the one") {
        // ,? greedy: comma first
        return if scan.get(e) == Some(',') {
            Some(vec![e + 1, e])
        } else {
            Some(vec![e])
        };
    }
    if let Some(e) = scan.eq_ci(pos, "same as last time") {
        let mut ends = Vec::new();
        for gap in 0..=30usize {
            let g = e + gap;
            if g > scan.len() {
                break;
            }
            if scan.chars[e..g].contains(&')') {
                break;
            }
            if scan.get(g) == Some(',') {
                ends.push(g + 1);
            }
            ends.push(g);
        }
        return Some(ends);
    }
    None
}

// ------------------------------------------------------------- labels

/// One label alternative: sequence of literal / optional-separator
/// segments. Returns possible end positions in regex preference
/// order (greedy optional segments first).
#[derive(Clone, Copy)]
enum Seg {
    Lit(&'static str),
    /// `[_ ]?`
    OptUnderscoreSpace,
    /// `[-_]?`
    OptDashUnderscore,
    /// `[-_]` required
    DashUnderscore,
    /// `s?`
    OptS,
}

use Seg::*;

const LABEL_ALTS: &[&[Seg]] = &[
    &[Lit("pass")],
    &[Lit("passcode")],
    &[Lit("psk")],
    &[Lit("salt")],
    &[Lit("nonce")],
    &[Lit("otp")],
    &[Lit("totp")],
    &[Lit("dsn")],
    &[Lit("mnemonic")],
    &[Lit("seed"), OptUnderscoreSpace, Lit("phrase")],
    &[Lit("backup"), OptUnderscoreSpace, Lit("code"), OptS],
    &[Lit("verification"), OptUnderscoreSpace, Lit("code")],
    &[Lit("connection"), OptUnderscoreSpace, Lit("string")],
    &[Lit("session"), OptUnderscoreSpace, Lit("id")],
    &[Lit("session"), OptUnderscoreSpace, Lit("token")],
    &[Lit("session"), OptUnderscoreSpace, Lit("key")],
    &[Lit("session"), OptUnderscoreSpace, Lit("cookie")],
    &[Lit("cookie")],
    &[
        Lit("x"),
        DashUnderscore,
        Lit("api"),
        OptDashUnderscore,
        Lit("key"),
    ],
    &[
        Lit("x"),
        DashUnderscore,
        Lit("auth"),
        OptDashUnderscore,
        Lit("token"),
    ],
    &[
        Lit("x"),
        DashUnderscore,
        Lit("access"),
        OptDashUnderscore,
        Lit("token"),
    ],
    &[Lit("x"), DashUnderscore, Lit("secret")],
    &[Lit("api"), OptDashUnderscore, Lit("key")],
    &[Lit("access"), OptUnderscoreSpace, Lit("key")],
    &[Lit("secret"), OptUnderscoreSpace, Lit("key")],
    &[Lit("private"), OptUnderscoreSpace, Lit("key")],
    &[Lit("signing"), OptUnderscoreSpace, Lit("key")],
    &[Lit("encryption"), OptUnderscoreSpace, Lit("key")],
    &[Lit("master"), OptUnderscoreSpace, Lit("key")],
    &[Lit("client"), OptUnderscoreSpace, Lit("secret")],
    &[Lit("auth"), OptUnderscoreSpace, Lit("token")],
    &[Lit("access"), OptUnderscoreSpace, Lit("token")],
    &[Lit("refresh"), OptUnderscoreSpace, Lit("token")],
];

fn match_segs(scan: &Scan, pos: usize, segs: &[Seg], out: &mut Vec<usize>) {
    if segs.is_empty() {
        out.push(pos);
        return;
    }
    match segs[0] {
        Lit(l) => {
            if let Some(e) = scan.eq_ci(pos, l) {
                match_segs(scan, e, &segs[1..], out);
            }
        }
        OptUnderscoreSpace => {
            if matches!(scan.get(pos), Some('_' | ' ')) {
                match_segs(scan, pos + 1, &segs[1..], out);
            }
            match_segs(scan, pos, &segs[1..], out);
        }
        OptDashUnderscore => {
            if matches!(scan.get(pos), Some('-' | '_')) {
                match_segs(scan, pos + 1, &segs[1..], out);
            }
            match_segs(scan, pos, &segs[1..], out);
        }
        DashUnderscore => {
            if matches!(scan.get(pos), Some('-' | '_')) {
                match_segs(scan, pos + 1, &segs[1..], out);
            }
        }
        OptS => {
            if let Some(e) = scan.eq_ci(pos, "s") {
                match_segs(scan, e, &segs[1..], out);
            }
            match_segs(scan, pos, &segs[1..], out);
        }
    }
}

pub(super) fn labels(scan: &mut Scan) -> Vec<RawCand> {
    let mut out: Vec<RawCand> = Vec::new();
    // a) label \\?["']? [ \t]*[:=][ \t]* value
    finditer(scan, &mut out, |scan, pos| {
        if !scan.boundary_before(pos) {
            return None;
        }
        for alt in LABEL_ALTS {
            let mut ends = Vec::new();
            match_segs(scan, pos, alt, &mut ends);
            for lend in ends {
                let mut p = lend;
                if scan.get(p) == Some('\\') {
                    p += 1;
                }
                if matches!(scan.get(p), Some('"' | '\'')) {
                    p += 1;
                }
                p = scan.skip_blank(p);
                if !matches!(scan.get(p), Some(':' | '=')) {
                    continue;
                }
                let vpos = scan.skip_blank(p + 1);
                // value: \\?"..." | \\?'...' | _VAL
                let mut vp = vpos;
                if scan.get(vp) == Some('\\') {
                    vp += 1;
                }
                let (v, q, end) = if let Some((s, e, end)) = quoted(scan, vp, '"', 4, 128) {
                    (scan.slice(s, e), true, end)
                } else if let Some((s, e, end)) = quoted(scan, vp, '\'', 4, 128) {
                    (scan.slice(s, e), true, end)
                } else if let Some(end) = val_token(scan, vpos, 4, 128) {
                    (scan.slice(vpos, end), false, end)
                } else {
                    continue;
                };
                let lab = scan.lower_slice(pos, lend);
                if lab.contains("backup") || lab.contains("verification") {
                    return Some((end, None)); // handled by list capture
                }
                let mut v = v;
                if v.trim().contains(' ')
                    && !["pass", "seed", "mnemonic", "connection", "dsn"]
                        .iter()
                        .any(|w| lab.contains(w))
                {
                    v = v.split_whitespace().next().unwrap_or("").to_string();
                }
                let cand = ok_value(v.trim(), q).and_then(|v| {
                    if ["pass", "salt", "nonce", "cookie"].contains(&lab.as_str())
                        && !v.chars().any(|c| c.is_numeric())
                        && v.chars().count() < 12
                    {
                        None
                    } else {
                        Some((v, format!("{lab}: "), String::new(), 0, "label3"))
                    }
                });
                return Some((end, cand));
            }
        }
        None
    });
    // b) backup / verification code lists
    if scan.contains_ci("backup") || scan.contains_ci("verification") {
        backup_codes(scan, &mut out);
    }
    // c) XML tags
    if scan.chars.contains(&'<') {
        xml_tags(scan, &mut out);
    }
    // d) Authorization: Token/ApiKey <v>
    if scan.contains_ci("authorization") {
        finditer(scan, &mut out, |scan, pos| {
            let e = scan.eq_ci(pos, "authorization")?;
            let p = scan.skip_blank(e);
            if scan.get(p) != Some(':') {
                return None;
            }
            let p = scan.skip_blank(p + 1);
            let p = ["token", "apikey", "api-key"]
                .iter()
                .find_map(|w| scan.eq_ci(p, w))?;
            let p2 = scan.skip_blank(p);
            if p2 == p {
                return None;
            }
            let end = token_run(scan, p2, 4, 128, |c| {
                !c.is_whitespace() && c != '"' && c != '\''
            })?;
            let v = scan.slice(p2, end);
            Some((
                end,
                ok_value(&v, false).map(|v| {
                    (
                        v,
                        "authorization token ".to_string(),
                        String::new(),
                        0,
                        "label3",
                    )
                }),
            ))
        });
    }
    // e) Cookie / Set-Cookie session-ish name=value
    if scan.contains_ci("cookie") {
        finditer(scan, &mut out, |scan, pos| {
            let e = scan
                .eq_ci(pos, "set-cookie")
                .or_else(|| scan.eq_ci(pos, "cookie"))?;
            let p = scan.skip_blank(e);
            if scan.get(p) != Some(':') {
                return None;
            }
            let p = scan.skip_blank(p + 1);
            // name: [^=\s;]* containing session|auth|token|sid, then =
            let mut nend = p;
            while scan
                .get(nend)
                .is_some_and(|c| c != '=' && c != ';' && !c.is_whitespace())
            {
                nend += 1;
            }
            if scan.get(nend) != Some('=') {
                return None;
            }
            let name = scan.lower_slice(p, nend);
            if !["session", "auth", "token", "sid"]
                .iter()
                .any(|w| name.contains(w))
            {
                return None;
            }
            let vpos = nend + 1;
            let end = token_run(scan, vpos, 4, 128, |c| {
                !c.is_whitespace() && c != ';' && c != '"' && c != '\''
            })?;
            let v = scan.slice(vpos, end);
            Some((
                end,
                ok_value(&v, false).map(|v| {
                    (
                        v,
                        "session cookie: ".to_string(),
                        String::new(),
                        0,
                        "label3",
                    )
                }),
            ))
        });
    }
    // f) query / form params
    if scan.chars.contains(&'?') || scan.chars.contains(&'&') {
        query_params(scan, &mut out);
    }
    // g) openssl ... pass:<value>
    if scan.contains_ci("openssl") {
        finditer(scan, &mut out, |scan, pos| {
            let e = scan.word_at(pos, "openssl")?;
            // [^\n]{0,80}? \bpass: lazy: first pass: that fits
            let mut p = e;
            while p < scan.len() && p - e <= 80 {
                if scan.chars[p] == '\n' {
                    return None;
                }
                if scan.boundary_before(p) {
                    if let Some(pe) = scan.eq_ci(p, "pass:") {
                        let end = token_run(scan, pe, 4, 128, |c| {
                            !c.is_whitespace() && c != '"' && c != '\''
                        })?;
                        let v = scan.slice(pe, end);
                        return Some((
                            end,
                            ok_value(&v, false)
                                .map(|v| (v, "password ".to_string(), String::new(), 0, "label3")),
                        ));
                    }
                }
                p += 1;
            }
            None
        });
    }
    out.truncate(16);
    out
}

pub(super) fn token_run<F>(scan: &Scan, pos: usize, min: usize, max: usize, ok: F) -> Option<usize>
where
    F: Fn(char) -> bool,
{
    let mut end = pos;
    while end < scan.len() && end - pos < max && ok(scan.chars[end]) {
        end += 1;
    }
    if end - pos >= min {
        Some(end)
    } else {
        None
    }
}

const QUERY_NAMES: &[&[Seg]] = &[
    &[Lit("api"), OptDashUnderscore, Lit("key")],
    &[Lit("access"), OptDashUnderscore, Lit("token")],
    &[Lit("auth"), OptDashUnderscore, Lit("token")],
    &[Lit("token")],
    &[Lit("secret")],
    &[Lit("password")],
    &[Lit("passwd")],
    &[Lit("pwd")],
    &[Lit("key")],
    &[Lit("signature")],
    &[Lit("sig")],
];

/// `[?&](name)=([^&\s"'<>]{4,128})` label3 style: context is
/// `name= ` / `://` (the union fallback variant with true context
/// windows lives in `union.rs`).
pub(super) fn query_params(scan: &mut Scan, out: &mut Vec<RawCand>) {
    finditer(scan, out, |scan, pos| {
        if !matches!(scan.get(pos), Some('?' | '&')) {
            return None;
        }
        for alt in QUERY_NAMES {
            let mut ends = Vec::new();
            match_segs(scan, pos + 1, alt, &mut ends);
            for nend in ends {
                if scan.get(nend) != Some('=') {
                    continue;
                }
                let vpos = nend + 1;
                let end = token_run(scan, vpos, 4, 128, |c| {
                    c != '&' && !c.is_whitespace() && !matches!(c, '"' | '\'' | '<' | '>')
                })?;
                let v = scan.slice(vpos, end);
                let name = scan.lower_slice(pos + 1, nend);
                let cand = ok_value(&v, false)
                    .map(|v| (v, format!("{name}= "), "://".to_string(), 0, "label3"));
                return Some((end, cand));
            }
        }
        None
    });
}

fn backup_codes(scan: &mut Scan, out: &mut Vec<RawCand>) {
    let mut matches = 0usize;
    let mut pos = 0;
    while pos < scan.len() && matches < 4 {
        if scan.expired(pos) {
            return;
        }
        let found = (|| {
            if !scan.boundary_before(pos) {
                return None;
            }
            let lend = ["backup", "verification"].iter().find_map(|w| {
                let e = scan.eq_ci(pos, w)?;
                let mut ends = Vec::new();
                let tail: &[Seg] = if *w == "backup" {
                    &[OptUnderscoreSpace, Lit("code"), OptS]
                } else {
                    &[OptUnderscoreSpace, Lit("code")]
                };
                match_segs(scan, e, tail, &mut ends);
                ends.into_iter().find(|&e| scan.boundary_after(e))
            })?;
            // [^:\n]{0,24} [:=]? \s* list — greedy gap, backtrack down
            for gap in (0..=24usize).rev() {
                let g = lend + gap;
                if g > scan.len() || scan.chars[lend..g].iter().any(|&c| c == ':' || c == '\n') {
                    continue;
                }
                for eq in [true, false] {
                    let mut p = g;
                    if eq {
                        if matches!(scan.get(p), Some(':' | '=')) {
                            p += 1;
                        } else {
                            continue;
                        }
                    }
                    p = scan.skip_space(p);
                    if let Some((toks, end)) = code_list(scan, p) {
                        return Some((toks, end));
                    }
                }
            }
            None
        })();
        match found {
            Some((toks, end)) => {
                matches += 1;
                for tok in toks.into_iter().take(8) {
                    if !STOPVAL.contains(&tok.to_lowercase().as_str())
                        && tok.chars().any(|c| c.is_numeric())
                    {
                        out.push((tok, "backup code: ".to_string(), String::new(), 0, "label3"));
                    }
                }
                pos = end.max(pos + 1);
            }
            None => pos += 1,
        }
    }
}

/// `(?:[A-Za-z0-9][A-Za-z0-9\-]{3,15}[,\s]+){0,7}[A-Za-z0-9][A-Za-z0-9\-]{3,15}`
fn code_list(scan: &Scan, pos: usize) -> Option<(Vec<String>, usize)> {
    let mut toks = Vec::new();
    let mut p = pos;
    loop {
        let end = token_run(scan, p, 4, 16, |c| c.is_ascii_alphanumeric() || c == '-')?;
        if !scan.chars[p].is_ascii_alphanumeric() {
            return None;
        }
        toks.push(scan.slice(p, end));
        if toks.len() >= 8 {
            return Some((toks, end));
        }
        // separator [,\s]+ then another token, if present
        let mut q = end;
        while scan.get(q).is_some_and(|c| c == ',' || c.is_whitespace()) {
            q += 1;
        }
        if q == end
            || !scan.get(q).is_some_and(|c| c.is_ascii_alphanumeric())
            || token_run(scan, q, 4, 16, |c| c.is_ascii_alphanumeric() || c == '-').is_none()
        {
            return Some((toks, end));
        }
        p = q;
    }
}

const XML_TAGS: &[&[Seg]] = &[
    &[Lit("password")],
    &[Lit("passwd")],
    &[Lit("pass")],
    &[Lit("secret")],
    &[Lit("token")],
    &[Lit("api"), OptDashUnderscore, Lit("key")],
    &[Lit("client"), OptDashUnderscore, Lit("secret")],
    &[Lit("private"), OptDashUnderscore, Lit("key")],
    &[Lit("salt")],
    &[Lit("nonce")],
];

fn xml_tags(scan: &mut Scan, out: &mut Vec<RawCand>) {
    finditer(scan, out, |scan, pos| {
        if scan.get(pos) != Some('<') {
            return None;
        }
        for alt in XML_TAGS {
            let mut ends = Vec::new();
            match_segs(scan, pos + 1, alt, &mut ends);
            for tend in ends {
                if scan.get(tend) != Some('>') {
                    continue;
                }
                let vstart = tend + 1;
                let mut vend = vstart;
                while vend < scan.len() && scan.chars[vend] != '<' {
                    vend += 1;
                    if vend - vstart > 128 {
                        break;
                    }
                }
                if !(4..=128).contains(&(vend - vstart)) {
                    continue;
                }
                // </tag> backreference, case-insensitive
                if scan.get(vend) != Some('<') || scan.get(vend + 1) != Some('/') {
                    continue;
                }
                let tag = scan.slice(pos + 1, tend);
                let close_end = scan.eq_ci(vend + 2, &tag.to_lowercase())?;
                if scan.get(close_end) != Some('>') {
                    continue;
                }
                let v = scan.slice(vstart, vend);
                let cand = ok_value(v.trim(), true).map(|v| {
                    (
                        v,
                        format!("{}: ", tag.to_lowercase()),
                        String::new(),
                        0,
                        "label3",
                    )
                });
                return Some((close_end + 1, cand));
            }
        }
        None
    });
}

// ------------------------------------------------------------- span_ext

pub(super) fn span_ext(scan: &mut Scan, cands: &[RawCand]) -> Vec<RawCand> {
    let mut out: Vec<RawCand> = Vec::new();
    // PEM header variants: -{0,5}BEGIN [A-Z ]*PRIVATE KEY-{0,5}
    let mut pos = 0;
    while pos < scan.len() {
        if scan.expired(pos) {
            break;
        }
        if let Some(bend) = scan.eq_ci(pos, "begin ") {
            // [A-Z ]*PRIVATE KEY: middle all caps/spaces
            let mut p = bend;
            while scan
                .get(p)
                .is_some_and(|c| c.is_ascii_uppercase() || c == ' ')
            {
                p += 1;
            }
            // backtrack: find PRIVATE KEY within the caps run
            let mut found = None;
            let mut q = bend;
            while q <= p {
                if let Some(e) = scan.eq_ci(q, "private key") {
                    if scan
                        .slice(bend, q)
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c == ' ')
                    {
                        found = Some(e);
                    }
                }
                q += 1;
            }
            if let Some(kend) = found {
                // dashes before (up to 5, leftmost match) and after
                let mut start = pos;
                let mut dashes = 0;
                while start > 0 && scan.chars[start - 1] == '-' && dashes < 5 {
                    start -= 1;
                    dashes += 1;
                }
                let mut end = kend;
                let mut td = 0;
                while scan.get(end) == Some('-') && td < 5 {
                    end += 1;
                    td += 1;
                }
                out.push((
                    scan.slice(start, end),
                    "private key ".to_string(),
                    String::new(),
                    0,
                    "pem3",
                ));
                pos = end;
                continue;
            }
        }
        pos += 1;
    }
    // labelled base64 body block
    if scan.chars.contains(&'\n')
        && ["private", "pem", "certificate"]
            .iter()
            .any(|w| scan.contains_ci(w))
    {
        b64_blocks(scan, &mut out);
    }
    // extend password-context candidates truncated at a symbol
    for (cand, before, after, prio, _src) in cands {
        let bl = before.to_lowercase();
        if !["password", "passwd", "pwd", "passcode", "passphrase"]
            .iter()
            .any(|w| bl.contains(w))
        {
            continue;
        }
        let cand_chars: Vec<char> = cand.chars().collect();
        let Some(i) = find_subslice(&scan.chars, &cand_chars) else {
            continue;
        };
        let j = i + cand_chars.len();
        if let Some(&c) = scan.chars.get(j) {
            if matches!(
                c,
                ';' | '?' | ':' | '!' | '@' | '#' | '$' | '%' | '^' | '&' | '*'
            ) {
                let tail_end = token_run(scan, j + 1, 1, 32, |c| {
                    c.is_ascii_alphanumeric()
                        || matches!(c, '!' | '@' | '#' | '$' | '%' | '^' | '&' | '*' | '_' | '-')
                });
                if let Some(tail_end) = tail_end {
                    let ext_full = format!("{cand}{}", scan.slice(j, tail_end));
                    let ext = ext_full
                        .trim_end_matches(['.', ',', ';', ':', '!', '?'])
                        .to_string();
                    if ext.chars().count() <= 128 && ext != *cand {
                        out.push((ext, before.clone(), after.clone(), *prio, "span-ext"));
                    }
                }
            }
        }
    }
    out.truncate(8);
    out
}

fn find_subslice(hay: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn b64_blocks(scan: &mut Scan, out: &mut Vec<RawCand>) {
    // (?:[A-Za-z0-9+/=]{40,128}[ \t]*\n){2,}[A-Za-z0-9+/=]{16,128}
    let is_b64 = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=');
    let mut pos = 0;
    while pos < scan.len() {
        if scan.expired(pos) {
            return;
        }
        // try a block starting at pos (line start-ish; regex can
        // start mid-line, leftmost wins)
        let mut p = pos;
        let mut lines = 0usize;
        let mut block_end = None;
        loop {
            let run_end = token_run(scan, p, 1, 129, is_b64);
            let Some(run_end) = run_end else { break };
            let run_len = run_end - p;
            let after_blank = scan.skip_blank(run_end.min(p + 128));
            if (40..=128).contains(&run_len)
                && scan.get(after_blank) == Some('\n')
                && run_end - p <= 128
            {
                lines += 1;
                p = after_blank + 1;
                // final line?
                if lines >= 2 {
                    if let Some(fend) = token_run(scan, p, 16, 128, is_b64) {
                        block_end = Some(fend);
                    }
                }
                continue;
            }
            break;
        }
        if let Some(end) = block_end {
            let prior = scan.lower_slice(pos.saturating_sub(128), pos);
            if ["private", "key", "pem", "certificate"]
                .iter()
                .any(|w| prior.contains(w))
            {
                let joined: String = scan.chars[pos..end]
                    .iter()
                    .filter(|c| !c.is_whitespace())
                    .take(256)
                    .collect();
                out.push((
                    joined,
                    "private key: ".to_string(),
                    String::new(),
                    0,
                    "pem3",
                ));
            }
            pos = end;
        } else {
            pos += 1;
        }
    }
}

// ------------------------------------------------- suppress / ctx_scope

fn is_label_name(cand: &str) -> bool {
    if cand.is_empty()
        || !cand.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        || !cand.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return false;
    }
    let segs: Vec<&str> = cand.split('_').filter(|s| !s.is_empty()).collect();
    segs.len() >= 2
        && segs
            .iter()
            .all(|s| LABELWORDS.contains(&s.to_lowercase().as_str()))
}

const CODEWORDS: &[&str] = &[
    "true",
    "false",
    "null",
    "none",
    "undefined",
    "required",
    "enabled",
    "disabled",
    "default",
    "string",
    "number",
    "boolean",
    "object",
    "array",
];

pub(super) fn suppress(cands: Vec<RawCand>) -> Vec<RawCand> {
    cands
        .into_iter()
        .filter(|c| {
            !is_label_name(&c.0)
                && !(c.0.chars().count() < 8 && CODEWORDS.contains(&c.0.to_lowercase().as_str()))
        })
        .collect()
}

pub(super) fn ctx_scope(cands: Vec<RawCand>) -> Vec<RawCand> {
    cands
        .into_iter()
        .map(|(cand, before, after, prio, src)| {
            let before = match before.rfind('\n') {
                Some(i) => {
                    let seg = &before[i + 1..];
                    let seg_low = seg.to_lowercase();
                    if seg.chars().count() >= 4
                        && ([
                            "password",
                            "passwd",
                            "secret",
                            "token",
                            "credential",
                            "bearer",
                            "authorization",
                            "private",
                            "api_key",
                            "api-key",
                            "apikey",
                        ]
                        .iter()
                        .any(|w| seg_low.contains(w)))
                    {
                        seg.to_string()
                    } else {
                        before
                    }
                }
                None => before,
            };
            (cand, before, after, prio, src)
        })
        .collect()
}
