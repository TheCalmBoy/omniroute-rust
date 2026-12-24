//! Extractor v2 port: split/escaped candidate recall.
//!
//! Faithful hand-rolled (zero-dependency, no regex crate) port of
//! `extractor2/extractor2.py`, which reuses Goblin (`round2/predict.py`)
//! as its base. The base layer here is the sibling goblin-rust extractor
//! run over each Goblin normalization variant (unescape / joined /
//! decoded / rot13, ported below from predict.py), exactly as Python v2
//! runs `G.extract_candidates` over `G._variants(text)`.
//!
//! Candidates are owned strings, not spans: joined/decoded candidates do
//! not exist as substrings of the input. `(cand, before, after, prio,
//! source)` mirrors the Python tuple. Bounded like Python: first 32768
//! chars scanned, at most 64 candidates, dedup by candidate string
//! (first — best-context — copy wins). Every new candidate is gated
//! (label / known prefix / structural markers / CLI form / marker-strong
//! decode, depth <= 2); base candidates are always included.
//!
//! Known deliberate deviations from Python, all measured in REPORT.md:
//! - Base extraction is goblin-rust's byte-level port (128 B label gap,
//!   byte semantics) instead of Python's regex extractor; context windows
//!   here are re-sliced to Python's last-64 / first-40 *chars*.
//! - Lone surrogates from `\uXXXX` / HTML entities become U+FFFD (Rust
//!   `String` cannot hold them; Python strings can).
//! - HTML named entities: common subset table, not the full HTML5 list.
//! - Unicode `\b` / `\s` / case folding approximated with Rust char
//!   classes (exact on ASCII, which is what the gates key on).
//!
//! Vendored into omniroute-rust for detector slice S1a (unwired);
//! the only change from the swarm original is the base extractor
//! call, now the sibling `base` module instead of the goblin crate.

use std::collections::HashSet;
use std::fmt;
use std::time::Instant;

#[derive(Clone, PartialEq, Eq)]
pub struct Cand2 {
    pub cand: String,
    pub before: String,
    pub after: String,
    pub prio: i64,
    pub source: &'static str,
}

/// Redacted: candidate/context strings are potential plaintext
/// secrets and must never reach logs via `Debug`.
impl fmt::Debug for Cand2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cand2")
            .field("cand_len", &self.cand.chars().count())
            .field("before_len", &self.before.chars().count())
            .field("after_len", &self.after.chars().count())
            .field("prio", &self.prio)
            .field("source", &self.source)
            .finish()
    }
}

fn expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|d| Instant::now() >= d)
}

type Raw = (String, String, String, i64, &'static str);

pub const MAX_SCAN_CHARS: usize = 32_768;
pub const MAX_CANDS: usize = 64;

// ---------------------------------------------------------------- helpers
fn s(chars: &[char], a: usize, b: usize) -> String {
    chars[a.min(chars.len())..b.min(chars.len())]
        .iter()
        .collect()
}
fn is_word(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphanumeric() || c == '_'
    } else {
        c.is_alphanumeric()
    }
}
fn is_space(c: char) -> bool {
    // Python re \s / str.strip whitespace (approx: Rust White_Space +
    // the \x1c-\x1f separators Python also treats as whitespace).
    if c.is_ascii() {
        matches!(
            c,
            ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}'..='\u{1f}'
        )
    } else {
        c.is_whitespace()
    }
}
fn ci_eq(c: char, p: char) -> bool {
    if c.is_ascii() {
        c.to_ascii_lowercase() == p
    } else {
        c == p || c.to_lowercase().next() == Some(p)
    }
}
fn eq_ci_at(chars: &[char], pos: usize, pat: &str) -> bool {
    let mut i = pos;
    for p in pat.chars() {
        match chars.get(i) {
            Some(&c) if ci_eq(c, p) => i += 1,
            _ => return false,
        }
    }
    true
}
fn eq_at(chars: &[char], pos: usize, pat: &str) -> bool {
    let mut i = pos;
    for p in pat.chars() {
        match chars.get(i) {
            Some(&c) if c == p => i += 1,
            _ => return false,
        }
    }
    true
}
fn strip_py(t: &str) -> &str {
    t.trim_matches(is_space)
}
fn entropy_chars(chars: &[char]) -> f64 {
    if chars.is_empty() {
        return 0.0;
    }
    let mut sorted: Vec<char> = chars.to_vec();
    sorted.sort_unstable();
    let n = chars.len() as f64;
    let mut ent = 0.0f64;
    let mut run = 1usize;
    for i in 1..=sorted.len() {
        if i == sorted.len() || sorted[i] != sorted[i - 1] {
            let p = run as f64 / n;
            ent -= p * p.log2();
            run = 1;
        } else {
            run += 1;
        }
    }
    ent
}
fn tokenlike_chars(chars: &[char]) -> bool {
    chars.len() >= 12
        && chars.iter().any(|c| c.is_ascii_digit() || c.is_numeric())
        && entropy_chars(chars) >= 3.0
}
fn tokenlike(t: &str) -> bool {
    let chars: Vec<char> = t.chars().collect();
    tokenlike_chars(&chars)
}

// Label alternatives in Python regex order. Each alt is segments joined
// by an optional [_-]? (e.g. api[_-]?key = ["api", "key"]).
const LABEL_ALTS: &[&[&str]] = &[
    &["api", "key"],
    &["secret"],
    &["password"],
    &["passwd"],
    &["passphrase"],
    &["pwd"],
    &["auth", "token"],
    &["access", "token"],
    &["refresh", "token"],
    &["token"],
    &["credential"],
    &["signing", "key"],
    &["private", "key"],
    &["client", "secret"],
    &["authorization"],
    &["bearer"],
];
const STRONG_LABEL_ALTS: &[&[&str]] = &[
    &["api", "key"],
    &["secret"],
    &["password"],
    &["passwd"],
    &["token"],
    &["credential"],
    &["auth", "token"],
];

fn match_alt(chars: &[char], pos: usize, alt: &[&str]) -> Option<usize> {
    if !eq_ci_at(chars, pos, alt[0]) {
        return None;
    }
    let mut end = pos + alt[0].len();
    if alt.len() > 1 {
        // [_-]?seg: try with separator first (regex greedy), then without.
        if matches!(chars.get(end), Some('_') | Some('-')) && eq_ci_at(chars, end + 1, alt[1]) {
            end += 1 + alt[1].len();
        } else if eq_ci_at(chars, end, alt[1]) {
            end += alt[1].len();
        } else {
            return None;
        }
    }
    Some(end)
}

/// _LABEL match anchored at pos (no boundary check; caller handles \b).
/// The trailing (?![a-z]) is case-insensitive in Python. `limit` is the
/// slice end for substring searches: a match ending at `limit` passes
/// the lookahead regardless of what follows in the full text.
fn label_match_at(chars: &[char], pos: usize, limit: usize) -> Option<usize> {
    // First-letter dispatch; group order preserves regex alternation
    // order among alternatives that can match at this position.
    let alts: &[&[&str]] = match chars.get(pos).map(|c| c.to_ascii_lowercase()) {
        Some('a') => &[LABEL_ALTS[0], LABEL_ALTS[6], LABEL_ALTS[7], LABEL_ALTS[14]],
        Some('s') => &[LABEL_ALTS[1], LABEL_ALTS[11]],
        Some('p') => &[
            LABEL_ALTS[2],
            LABEL_ALTS[3],
            LABEL_ALTS[4],
            LABEL_ALTS[5],
            LABEL_ALTS[12],
        ],
        Some('t') => &[LABEL_ALTS[9]],
        Some('c') => &[LABEL_ALTS[10], LABEL_ALTS[13]],
        Some('r') => &[LABEL_ALTS[8]],
        Some('b') => &[LABEL_ALTS[15]],
        _ => return None,
    };
    for alt in alts {
        if let Some(end) = match_alt(chars, pos, alt) {
            if end > limit {
                continue;
            }
            if end < limit && chars[end].is_ascii_alphabetic() {
                continue;
            }
            return Some(end);
        }
    }
    None
}

/// _LABEL.search over chars[a..b] with Python slice semantics.
fn label_find(chars: &[char], a: usize, b: usize) -> Option<(usize, usize)> {
    let b = b.min(chars.len());
    let mut pos = a;
    while pos < b {
        let boundary = pos == a || !is_word(chars[pos - 1]);
        if boundary {
            if let Some(end) = label_match_at(chars, pos, b) {
                return Some((pos, end));
            }
        }
        pos += 1;
    }
    None
}

fn label_finditer(chars: &[char]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < chars.len() {
        let boundary = pos == 0 || !is_word(chars[pos - 1]);
        if boundary {
            if let Some(end) = label_match_at(chars, pos, chars.len()) {
                out.push((pos, end));
                pos = end;
                continue;
            }
        }
        pos += 1;
    }
    out
}

fn known_match_at(chars: &[char], pos: usize) -> Option<usize> {
    // Python _KNOWN alternation order; xox[bpas]- expanded in place.
    // First-char dispatch preserves order within each group.
    let group: &[&str] = match chars.get(pos) {
        Some('s') => &[
            "sk-ant-",
            "sk-or-v1-",
            "sk-proj-",
            "sk_live_",
            "sk_test_",
            "shpat_",
            "sbp_",
            "sk-",
        ],
        Some('r') => &["rk_live_", "rk_test_", "r8_"],
        Some('w') => &["whsec_"],
        Some('g') => &[
            "gsk_",
            "ghp_",
            "gho_",
            "ghu_",
            "ghs_",
            "ghr_",
            "github_pat_",
            "glpat-",
        ],
        Some('x') => &["xoxb-", "xoxp-", "xoxa-", "xoxs-", "xai-"],
        Some('A') => &["AKIA", "ASIA", "AIza"],
        Some('h') => &["hf_"],
        Some('p') => &["pplx-", "pypi-"],
        Some('d') => &["dop_v1_"],
        Some('n') => &["npm_"],
        Some('S') => &["SG."],
        Some('l') => &["lin_api_"],
        _ => return None,
    };
    for p in group {
        if eq_at(chars, pos, p) {
            return Some(pos + p.len());
        }
    }
    None
}
fn known_search(chars: &[char]) -> bool {
    (0..chars.len()).any(|i| known_match_at(chars, i).is_some())
}
fn known_match_start(chars: &[char]) -> bool {
    known_match_at(chars, 0).is_some()
}
fn known_finditer(chars: &[char]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < chars.len() {
        if let Some(end) = known_match_at(chars, pos) {
            out.push((pos, end));
            pos = end;
        } else {
            pos += 1;
        }
    }
    out
}

fn begin_private_key_at(chars: &[char], pos: usize) -> bool {
    // (?i)begin [a-z ]*private key
    if !eq_ci_at(chars, pos, "begin ") {
        return false;
    }
    let start = pos + 6;
    let mut k = start;
    loop {
        if eq_ci_at(chars, k, "private key") {
            return true;
        }
        match chars.get(k) {
            Some(&c) if c.is_ascii_alphabetic() || c == ' ' => k += 1,
            _ => return false,
        }
    }
}

fn xox_at(chars: &[char], pos: usize) -> bool {
    eq_ci_at(chars, pos, "xox")
        && matches!(chars.get(pos + 3), Some(c) if matches!(c.to_ascii_lowercase(), 'b' | 'p' | 'a' | 's'))
        && chars.get(pos + 4) == Some(&'-')
}

/// _STRONG.search (case-insensitive, no word boundaries).
fn strong_search(chars: &[char]) -> bool {
    const LITS: &[&str] = &[
        "sk-", "sk_live_", "ghp_", "akia", "aiza", "glpat-", "gsk_", "hf_", "whsec_",
    ];
    for pos in 0..chars.len() {
        if LITS.iter().any(|p| eq_ci_at(chars, pos, p)) || xox_at(chars, pos) {
            return true;
        }
        if begin_private_key_at(chars, pos) {
            return true;
        }
        for alt in STRONG_LABEL_ALTS {
            if let Some(end) = match_alt(chars, pos, alt) {
                let mut i = end;
                while i < chars.len() && is_space(chars[i]) {
                    i += 1;
                }
                if matches!(chars.get(i), Some(':') | Some('=')) {
                    return true;
                }
            }
        }
    }
    false
}

/// Goblin _SECRET_MARK.search (case-insensitive, no word boundaries).
fn secret_mark_search(chars: &[char]) -> bool {
    const LITS: &[&str] = &[
        "secret",
        "password",
        "passwd",
        "token",
        "credential",
        "authorization",
        "bearer",
        "sk-",
        "ghp_",
        "akia",
        "aiza",
        "glpat-",
        "gsk_",
        "hf_",
        "whsec_",
    ];
    const ALTS: &[&[&str]] = &[&["api", "key"], &["private", "key"]];
    for pos in 0..chars.len() {
        if LITS.iter().any(|p| eq_ci_at(chars, pos, p)) || xox_at(chars, pos) {
            return true;
        }
        if ALTS.iter().any(|a| match_alt(chars, pos, a).is_some()) {
            return true;
        }
        if begin_private_key_at(chars, pos) {
            return true;
        }
    }
    false
}

fn is_ref(v: &str) -> bool {
    const REFS: &[&str] = &[
        "${",
        "vault:",
        "op://",
        "env:",
        "process.env",
        "os.environ",
        "<",
        "{{",
    ];
    REFS.iter().any(|p| v.starts_with(p))
}

// ------------------------------------------------------- Goblin base layer
// Port of round2/predict.py _unescape / _variants / _joined_variant /
// _decoded_variants / _rot13_variant. extract_candidates itself is the
// goblin-rust byte port, run per variant like Python v2 does.

fn homoglyph(c: char) -> char {
    // predict.py _HOMOGLYPH: Cyrillic/Greek lookalikes, fullwidth digits
    // and letters.
    match c {
        'а' => 'a',
        'е' => 'e',
        'о' => 'o',
        'р' => 'p',
        'с' => 'c',
        'х' => 'x',
        'у' => 'y',
        'А' => 'A',
        'В' => 'B',
        'Е' => 'E',
        'К' => 'K',
        'М' => 'M',
        'Н' => 'H',
        'О' => 'O',
        'Р' => 'P',
        'С' => 'C',
        'Т' => 'T',
        'Х' => 'X',
        'ο' => 'o',
        'α' => 'a',
        'ε' => 'e',
        'ι' => 'i',
        'ρ' => 'p',
        'τ' => 't',
        'ν' => 'v',
        'χ' => 'x',
        '０'..='９' => char::from_u32('0' as u32 + (c as u32 - '０' as u32)).unwrap_or(c),
        'Ａ'..='Ｚ' => char::from_u32('A' as u32 + (c as u32 - 'Ａ' as u32)).unwrap_or(c),
        'ａ'..='ｚ' => char::from_u32('a' as u32 + (c as u32 - 'ａ' as u32)).unwrap_or(c),
        _ => c,
    }
}

fn hex_val(c: char) -> Option<u32> {
    c.to_digit(16)
}

fn unescape(t: &str) -> String {
    let chars: Vec<char> = t.chars().collect();
    // ANSI escapes: \x1b\[[0-9;]*[A-Za-z]
    let mut v: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\u{1b}' && chars.get(i + 1) == Some(&'[') {
            let mut j = i + 2;
            while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == ';') {
                j += 1;
            }
            if j < chars.len() && chars[j].is_ascii_alphabetic() {
                i = j + 1;
                continue;
            }
        }
        v.push(chars[i]);
        i += 1;
    }
    // Zero-width removal, NUL removal, homoglyphs.
    let v: Vec<char> = v
        .into_iter()
        .filter(|c| {
            !matches!(
                c,
                '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}' | '\u{00ad}' | '\u{2060}' | '\0'
            )
        })
        .map(homoglyph)
        .collect();
    // \uXXXX then \xNN (Python order).
    let v = replace_escapes(&v, 'u', 4);
    let v = replace_escapes(&v, 'x', 2);
    let mut out: String = v.into_iter().collect();
    if out.contains("&#") || out.contains("&amp;") || out.contains("&quot;") {
        out = html_unescape(&out);
    }
    if out.contains('%') {
        let chars: Vec<char> = out.chars().collect();
        let mut res: Vec<char> = Vec::with_capacity(chars.len());
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == '%'
                && i + 2 < chars.len()
                && hex_val(chars[i + 1]).is_some()
                && hex_val(chars[i + 2]).is_some()
            {
                let val = hex_val(chars[i + 1]).unwrap() * 16 + hex_val(chars[i + 2]).unwrap();
                if (32..127).contains(&val) {
                    res.push(char::from_u32(val).unwrap_or('%'));
                } else {
                    res.extend_from_slice(&chars[i..i + 3]);
                }
                i += 3;
            } else {
                res.push(chars[i]);
                i += 1;
            }
        }
        out = res.into_iter().collect();
    }
    out
}

fn replace_escapes(chars: &[char], kind: char, ndigits: usize) -> Vec<char> {
    if !chars.contains(&'\\') {
        return chars.to_vec();
    }
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\'
            && chars.get(i + 1) == Some(&kind)
            && i + 1 + ndigits < chars.len() + 1
            && i + 2 + ndigits <= chars.len()
            && chars[i + 2..i + 2 + ndigits]
                .iter()
                .all(|c| hex_val(*c).is_some())
        {
            let mut val = 0u32;
            for c in &chars[i + 2..i + 2 + ndigits] {
                val = val * 16 + hex_val(*c).unwrap();
            }
            // Python chr() of a surrogate stays a lone surrogate; Rust
            // cannot represent it, U+FFFD is the documented deviation.
            out.push(char::from_u32(val).unwrap_or('\u{fffd}'));
            i += 2 + ndigits;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn html_unescape(t: &str) -> String {
    // Subset of Python html.unescape: numeric (dec/hex, semicolon
    // optional) with HTML5 C1 remapping, common named entities with
    // semicolon, legacy amp/lt/gt/quot without.
    const NAMED: &[(&str, char)] = &[
        ("amp", '&'),
        ("lt", '<'),
        ("gt", '>'),
        ("quot", '"'),
        ("apos", '\''),
        ("nbsp", '\u{a0}'),
        ("copy", '©'),
        ("reg", '®'),
        ("trade", '™'),
        ("hellip", '…'),
        ("mdash", '—'),
        ("ndash", '–'),
        ("lsquo", '‘'),
        ("rsquo", '’'),
        ("ldquo", '“'),
        ("rdquo", '”'),
        ("laquo", '«'),
        ("raquo", '»'),
        ("times", '×'),
        ("divide", '÷'),
        ("plusmn", '±'),
        ("deg", '°'),
        ("micro", 'µ'),
        ("para", '¶'),
        ("middot", '·'),
        ("bull", '•'),
        ("euro", '€'),
        ("pound", '£'),
        ("yen", '¥'),
        ("cent", '¢'),
        ("curren", '¤'),
        ("sect", '§'),
        ("uml", '¨'),
        ("ordf", 'ª'),
        ("ordm", 'º'),
        ("iexcl", '¡'),
        ("iquest", '¿'),
        ("szlig", 'ß'),
        ("agrave", 'à'),
        ("aacute", 'á'),
        ("eacute", 'é'),
        ("egrave", 'è'),
        ("ccedil", 'ç'),
        ("ntilde", 'ñ'),
        ("ouml", 'ö'),
        ("uuml", 'ü'),
        ("auml", 'ä'),
        ("aring", 'å'),
        ("aelig", 'æ'),
        ("oslash", 'ø'),
        ("thorn", 'þ'),
        ("eth", 'ð'),
        ("alpha", 'α'),
        ("beta", 'β'),
        ("gamma", 'γ'),
        ("delta", 'δ'),
        ("pi", 'π'),
        ("sigma", 'σ'),
        ("omega", 'ω'),
        ("infin", '∞'),
        ("ne", '≠'),
        ("le", '≤'),
        ("ge", '≥'),
        ("minus", '−'),
        ("lowast", '∗'),
        ("radic", '√'),
        ("prop", '∝'),
        ("part", '∂'),
        ("int", '∫'),
        ("asymp", '≈'),
        ("equiv", '≡'),
        ("oplus", '⊕'),
        ("otimes", '⊗'),
        ("perp", '⊥'),
        ("sdot", '⋅'),
        ("larr", '←'),
        ("uarr", '↑'),
        ("rarr", '→'),
        ("darr", '↓'),
        ("harr", '↔'),
        ("spades", '♠'),
        ("clubs", '♣'),
        ("hearts", '♥'),
        ("diams", '♦'),
        ("check", '✓'),
        ("cross", '✗'),
        ("star", '★'),
        ("sol", '/'),
        ("bsol", '\\'),
        ("colon", ':'),
        ("semi", ';'),
        ("comma", ','),
        ("period", '.'),
        ("quest", '?'),
        ("excl", '!'),
        ("num", '#'),
        ("dollar", '$'),
        ("percnt", '%'),
        ("ast", '*'),
        ("plus", '+'),
        ("equals", '='),
        ("commat", '@'),
        ("lsqb", '['),
        ("rsqb", ']'),
        ("lcub", '{'),
        ("rcub", '}'),
        ("verbar", '|'),
        ("Hat", '^'),
        ("lowbar", '_'),
        ("grave", '`'),
        ("tilde", '~'),
    ];
    const C1: [u32; 32] = [
        0x20ac, 0x0081, 0x201a, 0x0192, 0x201e, 0x2026, 0x2020, 0x2021, 0x02c6, 0x2030, 0x0160,
        0x2039, 0x0152, 0x008d, 0x017d, 0x008f, 0x0090, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022,
        0x2013, 0x2014, 0x02dc, 0x2122, 0x0161, 0x203a, 0x0153, 0x009d, 0x017e, 0x0178,
    ];
    let chars: Vec<char> = t.chars().collect();
    let mut out = String::with_capacity(t.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '&' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        // Numeric entity.
        if chars.get(i + 1) == Some(&'#') {
            let (radix, start) = if matches!(chars.get(i + 2), Some('x') | Some('X')) {
                (16, i + 3)
            } else {
                (10, i + 2)
            };
            let mut j = start;
            let mut val: u64 = 0;
            while j < chars.len() {
                match chars[j].to_digit(radix) {
                    Some(d) => {
                        val = (val * radix as u64 + d as u64).min(0x110000);
                        j += 1;
                    }
                    None => break,
                }
            }
            if j > start {
                if chars.get(j) == Some(&';') {
                    j += 1;
                }
                let cp = if val == 0 || val > 0x10ffff || (0xd800..0xe000).contains(&val) {
                    0xfffd
                } else if (0x80..0xa0).contains(&val) {
                    C1[(val - 0x80) as usize]
                } else {
                    val as u32
                };
                out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                i = j;
                continue;
            }
        }
        // Named entity with semicolon (longest name wins).
        let mut best: Option<(usize, char)> = None;
        for (name, ch) in NAMED {
            let end = i + 1 + name.len();
            if eq_at(&chars, i + 1, name) && chars.get(end) == Some(&';') {
                if best.map_or(true, |(l, _)| name.len() > l) {
                    best = Some((name.len(), *ch));
                }
            }
        }
        if let Some((len, ch)) = best {
            out.push(ch);
            i += 1 + len + 1;
            continue;
        }
        // Legacy without semicolon: amp/lt/gt/quot not followed by
        // alnum or '=' (HTML5 rule, as Python implements).
        let mut legacy: Option<(usize, char)> = None;
        for (name, ch) in [("amp", '&'), ("lt", '<'), ("gt", '>'), ("quot", '"')] {
            if eq_at(&chars, i + 1, name) {
                let after = chars.get(i + 1 + name.len());
                if after.map_or(true, |c| !c.is_alphanumeric() && *c != '=') {
                    legacy = Some((name.len(), ch));
                }
            }
        }
        if let Some((len, ch)) = legacy {
            out.push(ch);
            i += 1 + len;
            continue;
        }
        out.push('&');
        i += 1;
    }
    out
}

/// CPython binascii.a2b_base64 (non-strict) semantics, probed against
/// Python 3.12: non-alphabet chars are discarded; '=' runs are ignored
/// unless they complete a padded quad (2 data + >=2 pads, or 3 data +
/// >=1 pad), at which point decoding stops and the rest is ignored;
/// at end of input, data%4==1 is an error and data%4 in {2,3} without
/// completing pads is "Incorrect padding". Callers append '=' padding
/// to a multiple of 4 exactly as the Python code does.
fn b64_decode_py(input: &[char], altchars: bool) -> Option<Vec<u8>> {
    fn val(c: char, altchars: bool) -> Option<u32> {
        let c = if altchars {
            match c {
                '-' => '+',
                '_' => '/',
                c => c,
            }
        } else {
            c
        };
        match c {
            'A'..='Z' => Some(c as u32 - 'A' as u32),
            'a'..='z' => Some(c as u32 - 'a' as u32 + 26),
            '0'..='9' => Some(c as u32 - '0' as u32 + 52),
            '+' => Some(62),
            '/' => Some(63),
            _ => None,
        }
    }
    let mut data: Vec<u32> = Vec::new();
    let mut i = 0;
    let mut stopped = false;
    while i < input.len() {
        let c = input[i];
        if c == '=' {
            let mut j = i;
            while j < input.len() && input[j] == '=' {
                j += 1;
            }
            let run = j - i;
            let rem = data.len() % 4;
            if (rem == 2 && run >= 2) || (rem == 3 && run >= 1) {
                stopped = true;
                break;
            }
            i = j;
        } else if let Some(v) = val(c, altchars) {
            data.push(v);
            i += 1;
        } else {
            i += 1; // discarded
        }
    }
    if !stopped {
        match data.len() % 4 {
            0 => {}
            _ => return None,
        }
    }
    let mut out = Vec::with_capacity(data.len() * 6 / 8);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for v in data {
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

fn b64_decode_padded(core: &[char], altchars: bool) -> Option<Vec<u8>> {
    let mut input: Vec<char> = core.to_vec();
    let pad = (4 - core.len() % 4) % 4;
    input.extend(std::iter::repeat('=').take(pad));
    b64_decode_py(&input, altchars)
}

fn b32_decode_py(core_upper: &[char]) -> Option<Vec<u8>> {
    // Python base64.b32decode after padding to a multiple of 8: only
    // core lengths %8 in {0,2,4,5,7} are valid.
    if !matches!(core_upper.len() % 8, 0 | 2 | 4 | 5 | 7) {
        return None;
    }
    let mut out = Vec::with_capacity(core_upper.len() * 5 / 8);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for &c in core_upper {
        let v = match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            '2'..='7' => c as u32 - '2' as u32 + 26,
            _ => return None,
        };
        acc = (acc << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

fn hex_decode(core: &[char]) -> Option<Vec<u8>> {
    if core.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(core.len() / 2);
    let mut i = 0;
    while i < core.len() {
        out.push((hex_val(core[i])? * 16 + hex_val(core[i + 1])?) as u8);
        i += 2;
    }
    Some(out)
}

fn is_printable_py(c: char) -> bool {
    // Python str.isprintable approximation.
    c == ' '
        || (!c.is_control()
            && !c.is_whitespace()
            && !matches!(
                c,
                '\u{00ad}' | '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}'
                    | '\u{feff}' | '\u{fff9}'..='\u{fffb}'
            ))
}

fn printable(raw: &[u8]) -> Option<String> {
    let dec = std::str::from_utf8(raw).ok()?;
    let chars: Vec<char> = dec.chars().collect();
    if chars.len() >= 8
        && chars.iter().filter(|c| is_printable_py(**c)).count() as f64 >= 0.95 * chars.len() as f64
    {
        Some(dec.to_string())
    } else {
        None
    }
}

fn unquote(t: &str) -> String {
    // urllib.parse.unquote (utf-8, errors=replace); '+' is literal.
    let chars: Vec<char> = t.chars().collect();
    let mut bytes: Vec<u8> = Vec::with_capacity(t.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%'
            && i + 2 < chars.len()
            && hex_val(chars[i + 1]).is_some()
            && hex_val(chars[i + 2]).is_some()
        {
            bytes
                .push((hex_val(chars[i + 1]).unwrap() * 16 + hex_val(chars[i + 2]).unwrap()) as u8);
            i += 3;
        } else {
            let mut buf = [0u8; 4];
            bytes.extend_from_slice(chars[i].encode_utf8(&mut buf).as_bytes());
            i += 1;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Goblin base extraction over one variant string, with Python context
/// windows (last 64 chars before, first 40 chars after).
///
/// The base extractor works on bytes with a 32 KiB scan cap, so a
/// candidate offset can land inside a multi-byte char (cap cutting
/// `é` in half, a value run starting mid-char). Clamp start up /
/// end down to char boundaries before slicing: the partial char
/// is excluded whole, never panicked on.
fn base_extract(
    variant: &str,
    deadline: Option<Instant>,
    incomplete: &mut bool,
) -> Vec<(String, String, String, i64)> {
    let (cands, base_incomplete) = super::base::extract_candidates(variant, deadline);
    *incomplete |= base_incomplete;
    cands
        .iter()
        .filter(|c| c.end <= variant.len() && c.start <= c.end)
        .filter_map(|c| {
            let start = ceil_boundary(variant, c.start);
            let end = floor_boundary(variant, c.end);
            if start > end {
                return None;
            }
            let cand = variant[start..end].to_string();
            let before: String = {
                let pre = &variant[..start];
                match pre.char_indices().rev().nth(63) {
                    Some((i, _)) => pre[i..].to_string(),
                    None => pre.to_string(),
                }
            };
            let after: String = variant[end..].chars().take(40).collect();
            Some((cand, before, after, c.priority as i64))
        })
        .collect()
}

/// Largest char boundary `<= i` (clamped to the string length).
fn floor_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Smallest char boundary `>= i` (clamped to the string length).
fn ceil_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn joined_variant(t: &str, deadline: Option<Instant>, incomplete: &mut bool) -> Option<String> {
    let chars: Vec<char> = t.chars().collect();
    let low: String = t.to_lowercase();
    if ![
        "api",
        "secret",
        "password",
        "passwd",
        "token",
        "credential",
        "private",
        "authorization",
    ]
    .iter()
    .any(|k| low.contains(k))
    {
        return None;
    }
    const ALTS: &[&[&str]] = &[
        &["api", "key"],
        &["secret"],
        &["password"],
        &["passwd"],
        &["token"],
        &["credential"],
        &["private", "key"],
        &["authorization"],
    ];
    // re.search(r"(?i)(...)\b[^A-Za-z0-9]{0,12}", t)
    let mut m_end: Option<usize> = None;
    'scan: for pos in 0..chars.len() {
        if pos % 4096 == 4095 && expired(deadline) {
            *incomplete = true;
            return None;
        }
        let alts: &[&[&str]] = match chars[pos].to_ascii_lowercase() {
            'a' => &[ALTS[0], ALTS[7]],
            's' => &[ALTS[1]],
            'p' => &[ALTS[2], ALTS[3], ALTS[6]],
            't' => &[ALTS[4]],
            'c' => &[ALTS[5]],
            _ => continue,
        };
        for alt in alts {
            if let Some(end) = match_alt(&chars, pos, alt) {
                // \b after the label: label ends with a word char, so
                // the next char must be non-word or end of text.
                if end < chars.len() && is_word(chars[end]) {
                    continue;
                }
                let mut e = end;
                while e < chars.len() && e - end < 12 && !chars[e].is_ascii_alphanumeric() {
                    e += 1;
                }
                m_end = Some(e);
                break 'scan;
            }
        }
    }
    let m_end = m_end?;
    let tail = &chars[m_end..(m_end + 400).min(chars.len())];
    // chunks = re.findall(r"[A-Za-z0-9_\-\.+/~=]{2,}", tail)[:24]
    let mut chunks: Vec<String> = Vec::new();
    let mut i = 0;
    while i < tail.len() && chunks.len() < 24 {
        if is_joined_chunk_char(tail[i]) {
            let start = i;
            while i < tail.len() && is_joined_chunk_char(tail[i]) {
                i += 1;
            }
            if i - start >= 2 {
                chunks.push(s(tail, start, i));
            }
        } else {
            i += 1;
        }
    }
    if chunks.len() < 3 {
        return None;
    }
    let tokenlike_n = chunks
        .iter()
        .filter(|c| {
            c.chars()
                .any(|ch| ch.is_ascii_digit() || ch.is_ascii_uppercase())
        })
        .count();
    if (tokenlike_n as f64) < 0.6 * chunks.len() as f64 {
        return None;
    }
    let total: usize = chunks.iter().map(|c| c.chars().count()).sum();
    if total as f64 / chunks.len() as f64 > 10.0 {
        return None;
    }
    let joined: String = chunks.concat();
    if joined.chars().count() < 16 {
        return None;
    }
    if !(joined.chars().any(|c| c.is_ascii_digit())
        && joined.chars().any(|c| c.is_ascii_uppercase()))
    {
        return None;
    }
    let mut out = s(&chars, 0, m_end);
    out.push_str(&joined);
    Some(out)
}

fn is_joined_chunk_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '/' | '~' | '=')
}

fn decoded_variants_base(t: &str, deadline: Option<Instant>, incomplete: &mut bool) -> Vec<String> {
    let chars: Vec<char> = t.chars().collect();
    // spans = re.findall(r"[A-Za-z0-9+/=_-]{24,}", t)[:24]
    let mut spans: Vec<Vec<char>> = Vec::new();
    let mut i = 0;
    while i < chars.len() && spans.len() < 24 {
        if is_span_char(chars[i]) {
            let start = i;
            while i < chars.len() && is_span_char(chars[i]) {
                i += 1;
            }
            if i - start >= 24 {
                spans.push(chars[start..i].to_vec());
            }
        } else {
            i += 1;
        }
    }
    let mut out: Vec<String> = Vec::new();
    for span in &spans {
        if expired(deadline) {
            *incomplete = true;
            break;
        }
        // s = span.strip("=")
        let mut a = 0;
        let mut b = span.len();
        while a < b && span[a] == '=' {
            a += 1;
        }
        while b > a && span[b - 1] == '=' {
            b -= 1;
        }
        let core = &span[a..b];
        let mut cands: Vec<Vec<u8>> = Vec::new();
        if core.len() >= 32 && core.len() % 2 == 0 && core.iter().all(|c| hex_val(*c).is_some()) {
            if let Some(raw) = hex_decode(core) {
                cands.push(raw);
            }
        }
        if let Some(raw) = b64_decode_padded(core, false) {
            cands.push(raw);
        }
        let upper: Vec<char> = core.iter().map(|c| c.to_ascii_uppercase()).collect();
        if let Some(raw) = b32_decode_py(&upper) {
            cands.push(raw);
        }
        for raw in cands {
            let dec = match std::str::from_utf8(&raw) {
                Ok(d) => d.to_string(),
                Err(_) => continue,
            };
            let dchars: Vec<char> = dec.chars().collect();
            if dchars.len() >= 8
                && dchars.iter().filter(|c| is_printable_py(**c)).count() as f64
                    >= 0.95 * dchars.len() as f64
                && secret_mark_search(&dchars)
                && strongish_decoded(&dchars)
            {
                out.push(dec);
                if out.len() >= 4 {
                    return out;
                }
            }
        }
    }
    out
}

fn is_span_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-')
}

/// The second regex in Goblin _decoded_variants:
/// (?i)(sk-|ghp_|akia|aiza|xox[bpas]-|glpat-|(api[_-]?key|secret|
/// password|token|credential)\s*[:=])
fn strongish_decoded(chars: &[char]) -> bool {
    const LITS: &[&str] = &["sk-", "ghp_", "akia", "aiza", "glpat-"];
    const ALTS: &[&[&str]] = &[
        &["api", "key"],
        &["secret"],
        &["password"],
        &["token"],
        &["credential"],
    ];
    for pos in 0..chars.len() {
        if LITS.iter().any(|p| eq_ci_at(chars, pos, p)) || xox_at(chars, pos) {
            return true;
        }
        for alt in ALTS {
            if let Some(end) = match_alt(chars, pos, alt) {
                let mut i = end;
                while i < chars.len() && is_space(chars[i]) {
                    i += 1;
                }
                if matches!(chars.get(i), Some(':') | Some('=')) {
                    return true;
                }
            }
        }
    }
    false
}

fn rot13(t: &str) -> String {
    t.chars()
        .map(|c| match c {
            'a'..='z' => {
                char::from_u32('a' as u32 + (c as u32 - 'a' as u32 + 13) % 26).unwrap_or(c)
            }
            'A'..='Z' => {
                char::from_u32('A' as u32 + (c as u32 - 'A' as u32 + 13) % 26).unwrap_or(c)
            }
            c => c,
        })
        .collect()
}

fn rot13_variant(t: &str) -> Option<String> {
    let chars: Vec<char> = t.chars().collect();
    let triggered = (0..chars.len()).any(|pos| {
        let group: &[&str] = match chars[pos].to_ascii_lowercase() {
            'f' => &["fx-", "frperg"],
            'c' => &["cnffjbeq", "creqragvny"],
            'g' => &["gbxra"],
            'n' => &["nhgubevmngvba", "nxvn", "nvzn"],
            'o' => &["orneer"],
            't' => &["tycng", "tuc_", "tfx_"],
            'j' => &["jufrp_"],
            _ => &[],
        };
        group.iter().any(|p| eq_ci_at(&chars, pos, p))
            || (chars[pos].to_ascii_lowercase() == 'n'
                && match_alt(&chars, pos, &["ncv", "xrl"]).is_some())
    });
    if !triggered {
        return None;
    }
    let dec = rot13(t);
    let dchars: Vec<char> = dec.chars().collect();
    // strong = (?i)(sk-|ghp_|akia|aiza|xox[bpas]-|glpat-|
    //          (api[_-]?key|secret|password|token)\s*[:=])
    const ALTS: &[&[&str]] = &[&["api", "key"], &["secret"], &["password"], &["token"]];
    let strong = {
        const LITS: &[&str] = &["sk-", "ghp_", "akia", "aiza", "glpat-"];
        (0..dchars.len()).any(|pos| {
            LITS.iter().any(|p| eq_ci_at(&dchars, pos, p))
                || xox_at(&dchars, pos)
                || ALTS.iter().any(|alt| {
                    match_alt(&dchars, pos, alt).map_or(false, |end| {
                        let mut i = end;
                        while i < dchars.len() && is_space(dchars[i]) {
                            i += 1;
                        }
                        matches!(dchars.get(i), Some(':') | Some('='))
                    })
                })
        })
    };
    if strong && !secret_mark_search(&chars) {
        Some(dec)
    } else {
        None
    }
}

/// Goblin _variants(text): unescaped, original (if different), joined,
/// decoded, rot13; capped at 8.
fn variants(text: &str, deadline: Option<Instant>, incomplete: &mut bool) -> Vec<String> {
    let truncated: String = text.chars().take(MAX_SCAN_CHARS).collect();
    let base = unescape(&truncated);
    let mut vs = vec![base.clone()];
    if base != truncated {
        vs.push(truncated);
    }
    if expired(deadline) {
        *incomplete = true;
        return vs;
    }
    if let Some(j) = joined_variant(&base, deadline, incomplete) {
        if j != base {
            vs.push(j);
        }
    }
    if expired(deadline) {
        *incomplete = true;
        return vs;
    }
    vs.extend(decoded_variants_base(&base, deadline, incomplete));
    if expired(deadline) {
        *incomplete = true;
        return vs;
    }
    if let Some(r) = rot13_variant(&base) {
        vs.push(r);
    }
    vs.truncate(8);
    vs
}

// ---------------------------------------------------------------- CLI / URL
fn boundary_before(chars: &[char], pos: usize) -> bool {
    pos == 0 || !is_word(chars[pos - 1])
}
fn boundary_after(chars: &[char], pos: usize) -> bool {
    // \b at pos where the preceding char is a word char.
    pos >= chars.len() || !is_word(chars[pos])
}
fn skip_spaces(chars: &[char], mut pos: usize) -> usize {
    while pos < chars.len() && is_space(chars[pos]) {
        pos += 1;
    }
    pos
}
/// CLI value run [^\s\"']{4,}: returns value end.
fn cli_value(chars: &[char], start: usize) -> Option<usize> {
    let mut end = start;
    while end < chars.len() && !is_space(chars[end]) && chars[end] != '"' && chars[end] != '\'' {
        end += 1;
    }
    if end - start >= 4 {
        Some(end)
    } else {
        None
    }
}
/// \s*=?\s*value with regex backtracking: the =-form is preferred, but
/// if its value is too short the value may start at the '=' itself.
fn eq_value(chars: &[char], pos: usize) -> Option<(usize, usize)> {
    let a = skip_spaces(chars, pos);
    if chars.get(a) == Some(&'=') {
        let vstart = skip_spaces(chars, a + 1);
        if let Some(vend) = cli_value(chars, vstart) {
            return Some((vstart, vend));
        }
    }
    cli_value(chars, a).map(|vend| (a, vend))
}
type CliMatch = (usize, usize, usize); // match end, value start, value end

/// Lazy [^\n]{0,80}?\s<literal> search after a command match: shortest
/// gap first, gap may not cross a newline, the \s itself may be one.
/// Returns the position just after the literal for the first gap whose
/// continuation `cont` succeeds.
fn lazy_gap<F: Fn(usize) -> Option<CliMatch>>(
    chars: &[char],
    cmd_end: usize,
    lit: &str,
    cont: F,
) -> Option<CliMatch> {
    let mut k = 0usize;
    loop {
        if k > 80 {
            return None;
        }
        let p = cmd_end + k;
        if p < chars.len() && is_space(chars[p]) && eq_at(chars, p + 1, lit) {
            if let Some(r) = cont(p + 1 + lit.len()) {
                return Some(r);
            }
        }
        // Extend the gap by one [^\n] char.
        if p >= chars.len() || chars[p] == '\n' {
            return None;
        }
        k += 1;
    }
}

fn cli_attempt(chars: &[char], pos: usize, pat: usize) -> Option<CliMatch> {
    let not_dash_word =
        |chars: &[char], p: usize| chars.get(p).map_or(true, |c| *c != '-' && !is_word(*c));
    match pat {
        // --password(?![-\w])\s*=\s*value
        0 => {
            if !eq_at(chars, pos, "--password") || !not_dash_word(chars, pos + 10) {
                return None;
            }
            let p = skip_spaces(chars, pos + 10);
            if chars.get(p) != Some(&'=') {
                return None;
            }
            let vs = skip_spaces(chars, p + 1);
            cli_value(chars, vs).map(|ve| (ve, vs, ve))
        }
        // --password(?![-\w])\s+value
        1 => {
            if !eq_at(chars, pos, "--password") || !not_dash_word(chars, pos + 10) {
                return None;
            }
            let vs = skip_spaces(chars, pos + 10);
            if vs == pos + 10 {
                return None;
            }
            cli_value(chars, vs).map(|ve| (ve, vs, ve))
        }
        // \bsshpass\s+-p\s*value
        2 => {
            if !boundary_before(chars, pos) || !eq_at(chars, pos, "sshpass") {
                return None;
            }
            let p = skip_spaces(chars, pos + 7);
            if p == pos + 7 || !eq_at(chars, p, "-p") {
                return None;
            }
            let vs = skip_spaces(chars, p + 2);
            cli_value(chars, vs).map(|ve| (ve, vs, ve))
        }
        // \b(?:mysql|mariadb|mysqldump)\b[^\n]{0,80}?\s-p<value>
        3 => {
            if !boundary_before(chars, pos) {
                return None;
            }
            for cmd in ["mysql", "mariadb", "mysqldump"] {
                if eq_at(chars, pos, cmd) && boundary_after(chars, pos + cmd.len()) {
                    return lazy_gap(chars, pos + cmd.len(), "-p", |vs| {
                        cli_value(chars, vs).map(|ve| (ve, vs, ve))
                    });
                }
            }
            None
        }
        // \bdocker\s+login\b[^\n]{0,80}?\s(?:-p|--password)\s*=?\s*value
        4 => {
            if !boundary_before(chars, pos) || !eq_at(chars, pos, "docker") {
                return None;
            }
            let p = skip_spaces(chars, pos + 6);
            if p == pos + 6 || !eq_at(chars, p, "login") || !boundary_after(chars, p + 5) {
                return None;
            }
            cli_flag_gap(chars, p + 5)
        }
        // \bredis-cli\b[^\n]{0,80}?\s-a\s+value
        5 => {
            if !boundary_before(chars, pos)
                || !eq_at(chars, pos, "redis-cli")
                || !boundary_after(chars, pos + 9)
            {
                return None;
            }
            lazy_gap(chars, pos + 9, "-a", |p| {
                let vs = skip_spaces(chars, p);
                if vs == p {
                    return None;
                }
                cli_value(chars, vs).map(|ve| (ve, vs, ve))
            })
        }
        // \b(?:mongosh|mongo)\b[^\n]{0,80}?\s(?:-p|--password)\s*=?\s*value
        6 => {
            if !boundary_before(chars, pos) {
                return None;
            }
            for cmd in ["mongosh", "mongo"] {
                if eq_at(chars, pos, cmd) && boundary_after(chars, pos + cmd.len()) {
                    return cli_flag_gap(chars, pos + cmd.len());
                }
            }
            None
        }
        // \bPGPASSWORD\s*=\s*value / \bMYSQL_PWD\s*=\s*value
        7 | 8 => {
            let name = if pat == 7 { "PGPASSWORD" } else { "MYSQL_PWD" };
            if !boundary_before(chars, pos) || !eq_at(chars, pos, name) {
                return None;
            }
            let p = skip_spaces(chars, pos + name.len());
            if chars.get(p) != Some(&'=') {
                return None;
            }
            let vs = skip_spaces(chars, p + 1);
            cli_value(chars, vs).map(|ve| (ve, vs, ve))
        }
        // ://:value@  (empty-user userinfo)
        9 => {
            if !eq_at(chars, pos, "://:") {
                return None;
            }
            let vs = pos + 4;
            let mut ve = vs;
            while ve < chars.len() && !is_space(chars[ve]) && chars[ve] != '@' && chars[ve] != '/' {
                ve += 1;
            }
            if ve - vs >= 4 && chars.get(ve) == Some(&'@') {
                Some((ve + 1, vs, ve))
            } else {
                None
            }
        }
        // \bpassword\s+value (netrc; context checked by caller)
        10 => {
            if !boundary_before(chars, pos) || !eq_at(chars, pos, "password") {
                return None;
            }
            let vs = skip_spaces(chars, pos + 8);
            if vs == pos + 8 {
                return None;
            }
            cli_value(chars, vs).map(|ve| (ve, vs, ve))
        }
        _ => None,
    }
}

/// Shared docker/mongo tail: lazy gap, then -p or --password flag.
fn cli_flag_gap(chars: &[char], cmd_end: usize) -> Option<CliMatch> {
    let mut k = 0usize;
    loop {
        if k > 80 {
            return None;
        }
        let p = cmd_end + k;
        if p < chars.len() && is_space(chars[p]) {
            let flag_end = if eq_at(chars, p + 1, "-p") {
                Some(p + 3)
            } else if eq_at(chars, p + 1, "--password")
                && chars
                    .get(p + 11)
                    .map_or(true, |c| *c != '-' && !is_word(*c))
            {
                Some(p + 11)
            } else {
                None
            };
            if let Some(fe) = flag_end {
                if let Some((vs, ve)) = eq_value(chars, fe) {
                    return Some((ve, vs, ve));
                }
            }
        }
        if p >= chars.len() || chars[p] == '\n' {
            return None;
        }
        k += 1;
    }
}

fn cli_cands(chars: &[char], deadline: Option<Instant>, incomplete: &mut bool) -> Vec<Raw> {
    let mut out: Vec<Raw> = Vec::new();
    let mut machine_ctx = false;
    for pos in 0..chars.len() {
        if pos % 4096 == 4095 && expired(deadline) {
            *incomplete = true;
            return out;
        }
        if boundary_before(chars, pos)
            && eq_ci_at(chars, pos, "machine")
            && boundary_after(chars, pos + 7)
        {
            machine_ctx = true;
            break;
        }
    }
    const FIRST: [char; 11] = ['-', '-', 's', 'm', 'd', 'r', 'm', 'P', 'M', ':', 'p'];
    for pat in 0..11usize {
        if pat == 10 && !machine_ctx {
            continue;
        }
        if expired(deadline) {
            *incomplete = true;
            return out;
        }
        let mut pos = 0;
        let mut steps = 0usize;
        while pos < chars.len() {
            steps += 1;
            if steps % 4096 == 1 && expired(deadline) {
                *incomplete = true;
                return out;
            }
            if chars[pos] != FIRST[pat] {
                pos += 1;
                continue;
            }
            match cli_attempt(chars, pos, pat) {
                Some((mend, vs, ve)) => {
                    let v_full = s(chars, vs, ve);
                    let v = v_full.trim_end_matches(['.', ',', ';']).to_string();
                    if !is_ref(&v) && !v.starts_with('-') {
                        let before = format!("password {}", s(chars, pos.saturating_sub(48), pos));
                        let after = s(chars, mend, (mend + 40).min(chars.len()));
                        out.push((v, before, after, 0, "cli"));
                    }
                    pos = mend.max(pos + 1);
                }
                None => pos += 1,
            }
        }
    }
    // Authorization: Basic <b64> decoded, password part.
    let mut pos = 0;
    let mut steps = 0usize;
    while pos < chars.len() {
        steps += 1;
        if steps % 4096 == 1 && expired(deadline) {
            *incomplete = true;
            return out;
        }
        let attempt = (|| -> Option<(usize, String)> {
            if !eq_ci_at(chars, pos, "authorization:") {
                return None;
            }
            let p = skip_spaces(chars, pos + 14);
            if !eq_ci_at(chars, p, "basic") {
                return None;
            }
            let gs = skip_spaces(chars, p + 5);
            if gs == p + 5 {
                return None;
            }
            let mut ge = gs;
            while ge < chars.len()
                && (chars[ge].is_ascii_alphanumeric() || matches!(chars[ge], '+' | '/' | '='))
            {
                ge += 1;
            }
            if ge - gs < 8 {
                return None;
            }
            let raw = b64_decode_padded(&chars[gs..ge], false)?;
            let dec = String::from_utf8(raw).ok()?;
            let (_, pw) = dec.split_once(':')?;
            if pw.chars().count() >= 4 {
                Some((ge, pw.to_string()))
            } else {
                Some((ge, String::new()))
            }
        })();
        match attempt {
            Some((mend, pw)) => {
                if !pw.is_empty() {
                    out.push((
                        pw,
                        "password authorization basic ".to_string(),
                        String::new(),
                        0,
                        "cli-basic",
                    ));
                }
                pos = mend.max(pos + 1);
            }
            None => {
                // Regex would still match (and consume) a Basic group
                // whose decode fails; replicate consumption when the
                // shape matched but decoding did not.
                if eq_ci_at(chars, pos, "authorization:") {
                    let p = skip_spaces(chars, pos + 14);
                    if eq_ci_at(chars, p, "basic") {
                        let gs = skip_spaces(chars, p + 5);
                        if gs > p + 5 {
                            let mut ge = gs;
                            while ge < chars.len()
                                && (chars[ge].is_ascii_alphanumeric()
                                    || matches!(chars[ge], '+' | '/' | '='))
                            {
                                ge += 1;
                            }
                            if ge - gs >= 8 {
                                pos = ge;
                                continue;
                            }
                        }
                    }
                }
                pos += 1;
            }
        }
    }
    out
}

// ---------------------------------------------------------------- escapes
fn bare_token(dec: &str) -> bool {
    let chars: Vec<char> = dec.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if is_bare_char(chars[i]) {
            let start = i;
            while i < chars.len() && is_bare_char(chars[i]) {
                i += 1;
            }
            if i - start >= 16 && tokenlike_chars(&chars[start..i]) {
                return true;
            }
        } else {
            i += 1;
        }
    }
    false
}
fn is_bare_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '/' | '=' | '~')
}

fn with_label(chars: &[char], pos: usize, dec: &str) -> Option<String> {
    let dchars: Vec<char> = dec.chars().collect();
    if strong_search(&dchars) || known_search(&dchars) {
        return Some(dec.to_string());
    }
    if let Some((ls, le)) = label_find(chars, pos.saturating_sub(64), pos) {
        let stripped = strip_py(dec);
        if tokenlike(stripped) {
            return Some(format!("{}: {}", s(chars, ls, le), stripped));
        }
    }
    None
}

fn escaped_variants(
    chars: &[char],
    text: &str,
    deadline: Option<Instant>,
    incomplete: &mut bool,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if expired(deadline) {
        *incomplete = true;
        return out;
    }
    // Double-escaped \\xNN / \\uXXXX: collapse one level, base unescape.
    if text.contains("\\\\x") || text.contains("\\\\u") {
        let t2 = text.replace("\\\\x", "\\x").replace("\\\\u", "\\u");
        let dec = unescape(&t2);
        let dchars: Vec<char> = dec.chars().collect();
        if strong_search(&dchars) || known_search(&dchars) || bare_token(&dec) {
            out.push(dec);
        }
    }
    if expired(deadline) {
        *incomplete = true;
        return out;
    }
    // Separator-spaced escape runs: \x73 \x6b, \x73,\x6b
    if spaced_escape_search(chars, deadline, incomplete) {
        let t2 = spaced_escape_sub(chars, deadline, incomplete);
        let dec = unescape(&t2);
        let dchars: Vec<char> = dec.chars().collect();
        if strong_search(&dchars) || known_search(&dchars) || bare_token(&dec) {
            out.push(dec);
        }
    }
    // Byte arrays [0x73, 0x6b, ...]
    let mut pos = 0;
    let mut steps = 0usize;
    while pos < chars.len() {
        steps += 1;
        if steps % 4096 == 1 && expired(deadline) {
            *incomplete = true;
            return out;
        }
        if chars[pos] != '0' {
            pos += 1;
            continue;
        }
        match byte_array_match(chars, pos) {
            Some((mend, bytes)) => {
                if let Ok(dec) = String::from_utf8(bytes) {
                    if let Some(v) = with_label(chars, pos, &dec) {
                        out.push(v);
                    }
                }
                pos = mend.max(pos + 1);
            }
            None => pos += 1,
        }
    }
    // Decimal code lists.
    let mut pos = 0;
    let mut steps = 0usize;
    while pos < chars.len() {
        steps += 1;
        if steps % 4096 == 1 && expired(deadline) {
            *incomplete = true;
            return out;
        }
        if !chars[pos].is_ascii_digit() {
            pos += 1;
            continue;
        }
        match decimal_array_match(chars, pos) {
            Some((mend, nums)) => {
                if nums.iter().all(|n| (32..127).contains(n)) {
                    let dec: String = nums.iter().filter_map(|n| char::from_u32(*n)).collect();
                    let dchars: Vec<char> = dec.chars().collect();
                    if strong_search(&dchars)
                        || known_search(&dchars)
                        || label_find(chars, pos.saturating_sub(64), pos).is_some()
                    {
                        if let Some(v) = with_label(chars, pos, &dec) {
                            out.push(v);
                        }
                    }
                }
                pos = mend.max(pos + 1);
            }
            None => pos += 1,
        }
    }
    out
}

/// One escape unit \[xu] + 2..4 hex at pos; returns unit end. The hex
/// run must be exactly 2..4 long for a following separator to match
/// (regex backtracking cannot shorten past a hex digit).
fn escape_unit(chars: &[char], pos: usize) -> Option<usize> {
    if chars.get(pos) != Some(&'\\') || !matches!(chars.get(pos + 1), Some('x') | Some('u')) {
        return None;
    }
    let mut j = pos + 2;
    while j < chars.len() && hex_val(chars[j]).is_some() {
        j += 1;
    }
    let run = j - (pos + 2);
    if (2..=4).contains(&run) {
        Some(j)
    } else {
        None
    }
}

fn spaced_escape_search(chars: &[char], deadline: Option<Instant>, incomplete: &mut bool) -> bool {
    // (\\[xu][0-9a-fA-F]{2,4}[\s,]+){4,}
    for start in 0..chars.len() {
        if start % 4096 == 4095 && expired(deadline) {
            *incomplete = true;
            return false;
        }
        if chars[start] != '\\' {
            continue;
        }
        let mut pos = start;
        let mut reps = 0;
        loop {
            match escape_unit(chars, pos) {
                Some(end) => {
                    let mut j = end;
                    while j < chars.len() && (is_space(chars[j]) || chars[j] == ',') {
                        j += 1;
                    }
                    if j == end {
                        break;
                    }
                    reps += 1;
                    pos = j;
                    if reps >= 4 {
                        return true;
                    }
                }
                None => break,
            }
        }
    }
    false
}

fn spaced_escape_sub(chars: &[char], deadline: Option<Instant>, incomplete: &mut bool) -> String {
    // re.sub(r"(\\[xu][0-9a-fA-F]{2,4})[\s,]+(?=\\[xu])", r"\1", t)
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut pos = 0;
    while pos < chars.len() {
        if pos % 4096 == 4095 && expired(deadline) {
            // Partial substitution: caller still unescapes what
            // was produced, but the result is marked incomplete.
            *incomplete = true;
            break;
        }
        if let Some(end) = escape_unit(chars, pos) {
            let mut j = end;
            while j < chars.len() && (is_space(chars[j]) || chars[j] == ',') {
                j += 1;
            }
            if j > end
                && chars.get(j) == Some(&'\\')
                && matches!(chars.get(j + 1), Some('x') | Some('u'))
            {
                out.extend_from_slice(&chars[pos..end]);
                pos = j;
                continue;
            }
        }
        out.push(chars[pos]);
        pos += 1;
    }
    out.into_iter().collect()
}

/// (?:0x[0-9a-fA-F]{1,2}[\s,]+){7,}0x[0-9a-fA-F]{1,2} anchored at pos.
/// Elements are consecutive via separators; regex prefers the most
/// reps, so with >=8 elements the match ends at the last element.
fn byte_array_match(chars: &[char], pos: usize) -> Option<(usize, Vec<u8>)> {
    let mut elems: Vec<(usize, u8)> = Vec::new(); // (hex end, value)
    let mut p = pos;
    loop {
        if !eq_at(chars, p, "0x") {
            break;
        }
        let mut j = p + 2;
        while j < chars.len() && hex_val(chars[j]).is_some() {
            j += 1;
        }
        if j == p + 2 {
            break;
        }
        let hex_end = (p + 4).min(j);
        let mut val = 0u32;
        for c in &chars[p + 2..hex_end] {
            val = val * 16 + hex_val(*c).unwrap();
        }
        elems.push((hex_end, val as u8));
        // Separator then next element?
        let mut k = hex_end;
        while k < chars.len() && (is_space(chars[k]) || chars[k] == ',') {
            k += 1;
        }
        if k == hex_end || !eq_at(chars, k, "0x") {
            break;
        }
        p = k;
    }
    if elems.len() >= 8 {
        let mend = elems[elems.len() - 1].0;
        Some((mend, elems.iter().map(|e| e.1).collect()))
    } else {
        None
    }
}

/// (?:\b\d{2,3}[\s,]+){7,}\d{2,3}\b anchored at pos.
fn decimal_array_match(chars: &[char], pos: usize) -> Option<(usize, Vec<u32>)> {
    if !boundary_before(chars, pos) {
        return None;
    }
    let mut elems: Vec<(usize, u32)> = Vec::new(); // (digit end, value)
    let mut p = pos;
    loop {
        let mut j = p;
        while j < chars.len() && chars[j].is_ascii_digit() {
            j += 1;
        }
        let run = j - p;
        if !(2..=3).contains(&run) {
            break;
        }
        let val: u32 = chars[p..j]
            .iter()
            .fold(0u32, |a, c| a * 10 + (*c as u32 - '0' as u32));
        elems.push((j, val));
        let mut k = j;
        while k < chars.len() && (is_space(chars[k]) || chars[k] == ',') {
            k += 1;
        }
        if k == j || k >= chars.len() || !chars[k].is_ascii_digit() {
            break;
        }
        p = k;
    }
    if elems.len() < 8 {
        return None;
    }
    // Final element needs \b after it; if the last element is followed
    // by a word char, regex backtracks one rep (final = previous
    // element, followed by a separator).
    let last_end = elems[elems.len() - 1].0;
    if boundary_after(chars, last_end) {
        Some((last_end, elems.iter().map(|e| e.1).collect()))
    } else if elems.len() >= 9 {
        let n = elems.len() - 1;
        Some((elems[n - 1].0, elems[..n].iter().map(|e| e.1).collect()))
    } else {
        None
    }
}

// ---------------------------------------------------------------- decoding
/// Hard node budget for one top-level `decode_once` call. The
/// label= and prefix: branches both recurse on suffixes of the
/// span, so without memoisation a crafted span ("aa=bb:" x30,
/// reached by b64-decoding "YWE9YmI6" x30 + "JQ==") branches
/// exponentially in depth. Memoising visited stripped
/// suffixes collapses that to the distinct suffixes (linear);
/// the node budget + deadline check bound what remains. First
/// visit wins, branch order unchanged, so outputs are the same
/// set in the same first-occurrence order as the naive recursion
/// (duplicates the naive version emitted were deduped downstream
/// by decoded-string `seen` anyway).
const MAX_DECODE_NODES: usize = 256;

struct DecodeState {
    seen: HashSet<String>,
    nodes: usize,
    deadline: Option<Instant>,
    incomplete: bool,
}

impl DecodeState {
    fn new(deadline: Option<Instant>) -> Self {
        DecodeState {
            seen: HashSet::new(),
            nodes: 0,
            deadline,
            incomplete: false,
        }
    }
    /// Reset per top-level span: the same span text under a
    /// different label context must decode again for that label.
    /// The node budget is per span; deadline/incomplete carry
    /// across spans.
    fn begin_span(&mut self) {
        self.seen.clear();
        self.nodes = 0;
    }
}

fn decode_once(span: &str, out: &mut Vec<Vec<u8>>, depth: usize, state: &mut DecodeState) {
    if depth > 64 {
        state.incomplete = true;
        return;
    }
    if state.nodes >= MAX_DECODE_NODES {
        state.incomplete = true;
        return;
    }
    if state.nodes % 16 == 0 && expired(state.deadline) {
        state.incomplete = true;
        return;
    }
    let s = strip_py(span).trim_matches(['"', '\'']);
    if state.seen.contains(s) {
        return;
    }
    state.seen.insert(s.to_string());
    state.nodes += 1;
    let chars: Vec<char> = s.chars().collect();
    // label=<encoded> suffix
    if chars.len() >= 3 && chars[0].is_ascii_alphabetic() {
        let mut j = 1;
        while j < chars.len()
            && (chars[j].is_ascii_alphanumeric() || chars[j] == '_' || chars[j] == '-')
        {
            j += 1;
        }
        // [A-Za-z][A-Za-z0-9_\-]{1,30}= : run after first char is
        // j-1 chars; only an exact fit before '=' can match.
        if (1..=30).contains(&(j - 1)) && chars.get(j) == Some(&'=') {
            let rest: String = chars[j + 1..].iter().collect();
            decode_once(&rest, out, depth + 1, state);
        }
    }
    // prefix:<encoded> (colon within first 24 chars)
    if let Some(idx) = chars.iter().take(24).position(|c| *c == ':') {
        let rest: String = chars[idx + 1..].iter().collect();
        decode_once(&rest, out, depth + 1, state);
    }
    let core_end = {
        let mut e = chars.len();
        while e > 0 && chars[e - 1] == '=' {
            e -= 1;
        }
        e
    };
    let core = &chars[..core_end];
    if core.len() >= 16 && core.len() % 2 == 0 && core.iter().all(|c| hex_val(*c).is_some()) {
        if let Some(raw) = hex_decode(core) {
            out.push(raw);
        }
    }
    if core.len() >= 16
        && core
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '_' | '-'))
    {
        if let Some(raw) = b64_decode_padded(core, false) {
            out.push(raw);
        }
        if let Some(raw) = b64_decode_padded(core, true) {
            out.push(raw);
        }
    }
    if core.len() >= 16 {
        let upper: Vec<char> = core.iter().map(|c| c.to_ascii_uppercase()).collect();
        if upper.iter().all(|c| matches!(c, 'A'..='Z' | '2'..='7')) {
            if let Some(raw) = b32_decode_py(&upper) {
                out.push(raw);
            }
        }
    }
}

fn decoded_variants_v2(
    text: &str,
    deadline: Option<Instant>,
    incomplete: &mut bool,
) -> Vec<String> {
    if expired(deadline) {
        *incomplete = true;
        return Vec::new();
    }
    let base = unescape(text);
    let bchars: Vec<char> = base.chars().collect();
    // spans: [A-Za-z0-9+/=_%\-]{20,} runs, then wrapped-b64 lines.
    let mut spans: Vec<(String, usize)> = Vec::new();
    let mut i = 0;
    while i < bchars.len() {
        if is_v2_span_char(bchars[i]) {
            let start = i;
            while i < bchars.len() && is_v2_span_char(bchars[i]) {
                i += 1;
            }
            if i - start >= 20 {
                spans.push((s(&bchars, start, i), start));
            }
        } else {
            i += 1;
        }
    }
    // Wrapped base64: (?:[A-Za-z0-9+/=]{16,}\n){1,}[A-Za-z0-9+/=]{8,}
    // Attempted at run starts only (a match starting inside a run
    // cannot succeed where the run start failed: subsequent lines are
    // identical and the first run is only shorter).
    let mut pos = 0;
    while pos < bchars.len() {
        if is_wrap_char(bchars[pos]) && (pos == 0 || !is_wrap_char(bchars[pos - 1])) {
            if let Some((mend, joined)) = wrapped_b64_match(&bchars, pos) {
                spans.push((joined, pos));
                pos = mend;
                continue;
            }
        }
        pos += 1;
    }
    spans.truncate(32);

    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut decode_state = DecodeState::new(deadline);
    for (span, spos) in &spans {
        if expired(deadline) {
            *incomplete = true;
            break;
        }
        let label_before =
            label_find(&bchars, spos.saturating_sub(64), *spos).map(|(a, b)| s(&bchars, a, b));
        let mut frontier: Vec<String> = vec![span.clone()];
        for depth in 0..2 {
            let mut nxt: Vec<String> = Vec::new();
            for sp in &frontier {
                if expired(deadline) {
                    *incomplete = true;
                    return out;
                }
                let mut raws: Vec<Vec<u8>> = Vec::new();
                decode_state.begin_span();
                decode_once(sp, &mut raws, 0, &mut decode_state);
                *incomplete |= decode_state.incomplete;
                let mut cands: Vec<Option<String>> = raws.iter().map(|r| printable(r)).collect();
                if sp.contains('%') {
                    cands.push(Some(unquote(sp)));
                }
                for dec in cands.into_iter().flatten() {
                    if !seen.insert(dec.clone()) {
                        continue;
                    }
                    let dchars: Vec<char> = dec.chars().collect();
                    let stripped = strip_py(&dec);
                    if strong_search(&dchars) {
                        out.push(dec.clone());
                    } else if let Some(lab) = &label_before {
                        if tokenlike(stripped) && !stripped.contains(' ') {
                            out.push(format!("{lab}: {stripped}"));
                        } else if tokenlike(stripped)
                            && !stripped.contains(' ')
                            && stripped.chars().count() >= 16
                            && stripped.chars().all(is_bare_char)
                        {
                            out.push(stripped.to_string());
                        }
                    } else if tokenlike(stripped)
                        && !stripped.contains(' ')
                        && stripped.chars().count() >= 16
                        && stripped.chars().all(is_bare_char)
                    {
                        out.push(stripped.to_string());
                    }
                    if depth == 0 {
                        // Second layer even when this layer emitted.
                        let inner: Vec<char> = dec.chars().collect();
                        let mut found = 0;
                        let mut j = 0;
                        while j < inner.len() && found < 4 {
                            if is_v2_span_char(inner[j]) {
                                let start = j;
                                while j < inner.len() && is_v2_span_char(inner[j]) {
                                    j += 1;
                                }
                                if j - start >= 20 {
                                    nxt.push(s(&inner, start, j));
                                    found += 1;
                                }
                            } else {
                                j += 1;
                            }
                        }
                        if dec.contains('%') {
                            nxt.push(dec.clone());
                        }
                    }
                }
            }
            nxt.truncate(8);
            frontier = nxt;
            if out.len() >= 6 {
                return out;
            }
        }
    }
    out
}

fn is_v2_span_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '%' | '-')
}
fn is_wrap_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')
}

fn wrapped_b64_match(chars: &[char], pos: usize) -> Option<(usize, String)> {
    // Consecutive lines of wrap chars separated by single '\n'.
    let mut lines: Vec<(usize, usize)> = Vec::new(); // (start, end)
    let mut p = pos;
    loop {
        let start = p;
        while p < chars.len() && is_wrap_char(chars[p]) {
            p += 1;
        }
        if p == start {
            break;
        }
        lines.push((start, p));
        if chars.get(p) == Some(&'\n') && chars.get(p + 1).map_or(false, |c| is_wrap_char(*c)) {
            p += 1;
        } else {
            break;
        }
    }
    // Largest reps r>=1 with lines[0..r] >=16 and final line r >=8.
    if lines.len() < 2 {
        return None;
    }
    let mut r = lines.len() - 1;
    loop {
        if r >= 1 && lines[..r].iter().all(|(a, b)| b - a >= 16) && lines[r].1 - lines[r].0 >= 8 {
            let mut joined = String::new();
            for (a, b) in &lines[..=r] {
                joined.extend(&chars[*a..*b]);
            }
            return Some((lines[r].1, joined));
        }
        if r == 0 {
            return None;
        }
        r -= 1;
    }
}

// ---------------------------------------------------------------- joins
fn is_chunk_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '~')
}

/// _SEP alternatives in regex order, each with greedy quantifiers.
/// Returns every alternative's match end at pos (deduped, order kept):
/// a later alternative can succeed where the first is not followed by
/// a chunk (e.g. " -'cd'": alt2 " -" then quote, alt4 " " then "-").
fn sep_options(chars: &[char], pos: usize) -> ([usize; 5], usize) {
    let mut opts = [0usize; 5];
    let mut n = 0usize;
    let mut push = |e: usize| {
        if e > pos && !opts[..n].contains(&e) {
            opts[n] = e;
            n += 1;
        }
    };
    let spaces_tabs = |mut p: usize| {
        while p < chars.len() && matches!(chars[p], ' ' | '\t') {
            p += 1;
        }
        p
    };
    let newline = |p: usize| -> Option<usize> {
        if chars.get(p) == Some(&'\r') && chars.get(p + 1) == Some(&'\n') {
            Some(p + 2)
        } else if chars.get(p) == Some(&'\n') {
            Some(p + 1)
        } else {
            None
        }
    };
    // alt1: [ \t]*\\[ \t]*\r?\n[ \t]*
    {
        let a = spaces_tabs(pos);
        if chars.get(a) == Some(&'\\') {
            let b = spaces_tabs(a + 1);
            if let Some(n) = newline(b) {
                push(spaces_tabs(n));
            }
        }
    }
    // alt2: [ \t]*(?:\+|\||/|\.|:|-)[ \t]*
    {
        let a = spaces_tabs(pos);
        if chars
            .get(a)
            .map_or(false, |c| matches!(c, '+' | '|' | '/' | '.' | ':' | '-'))
        {
            push(spaces_tabs(a + 1));
        }
    }
    // alt3: [ \t]*\r?\n[ \t]*
    {
        let a = spaces_tabs(pos);
        if let Some(n) = newline(a) {
            push(spaces_tabs(n));
        }
    }
    // alt4: [ \t]+
    {
        let a = spaces_tabs(pos);
        if a > pos {
            push(a);
        }
    }
    // alt5: ["'`]+[ \t]*\+?[ \t]*["'`]*
    {
        let mut q = pos;
        while q < chars.len() && matches!(chars[q], '"' | '\'' | '`') {
            q += 1;
        }
        if q > pos {
            let a = spaces_tabs(q);
            let b = if chars.get(a) == Some(&'+') { a + 1 } else { a };
            let c = spaces_tabs(b);
            let mut r = c;
            while r < chars.len() && matches!(chars[r], '"' | '\'' | '`') {
                r += 1;
            }
            push(r);
        }
    }
    (opts, n)
}

fn parse_chunk_ranges(chars: &[char]) -> Vec<(usize, usize)> {
    let mut chunks: Vec<(usize, usize)> = Vec::new();
    let mut pos = 0;
    loop {
        let start = pos;
        while pos < chars.len() && is_chunk_char(chars[pos]) {
            pos += 1;
        }
        if pos == start {
            break;
        }
        chunks.push((start, pos));
        let (opts, n) = sep_options(chars, pos);
        if n > 0 && opts[0] > pos {
            pos = opts[0];
        } else {
            break;
        }
    }
    chunks
}

/// re.match(r"(<first>{min,}(?:_SEP_CHUNK)+)") extent. First chunk is
/// greedy; it only backtracks (to just before a '-') when no separator
/// + chunk follows the maximal run, matching regex preference for the
/// cases that change the extent.
fn mm_match<F: Fn(char) -> bool>(chars: &[char], first_min: usize, first_char: F) -> Option<usize> {
    let mut run = 0;
    while run < chars.len() && first_char(chars[run]) {
        run += 1;
    }
    if run < first_min {
        return None;
    }
    // First-length options lazily: maximal run, then just-before-'-'
    // positions descending (only generated if earlier options fail).
    let mut next_first = Some(run);
    while let Some(first_len) = next_first {
        next_first = {
            let mut k = first_len;
            let mut found = None;
            while k > first_min {
                k -= 1;
                if chars[k] == '-' && k >= first_min {
                    found = Some(k);
                    break;
                }
            }
            found
        };
        let mut pos = first_len;
        let mut reps = 0;
        loop {
            let mut advanced = false;
            let (opts, n) = sep_options(chars, pos);
            for &sep_end in &opts[..n] {
                let mut cend = sep_end;
                while cend < chars.len() && is_chunk_char(chars[cend]) {
                    cend += 1;
                }
                if cend > sep_end {
                    pos = cend;
                    reps += 1;
                    advanced = true;
                    break;
                }
            }
            if !advanced {
                break;
            }
        }
        if reps >= 1 {
            return Some(pos);
        }
    }
    None
}

fn label_tail_cands(chars: &[char], deadline: Option<Instant>, incomplete: &mut bool) -> Vec<Raw> {
    let mut out: Vec<Raw> = Vec::new();
    if expired(deadline) {
        *incomplete = true;
        return out;
    }
    for (idx, (ls, le)) in label_finditer(chars).into_iter().enumerate() {
        if idx % 64 == 0 && expired(deadline) {
            *incomplete = true;
            break;
        }
        let label = s(chars, ls, le);
        let tail = &chars[le..(le + 420).min(chars.len())];
        let mut skip = 0;
        while skip < tail.len()
            && (is_space(tail[skip])
                || matches!(tail[skip], '"' | '\'' | '`' | ':' | '=' | '/' | '>' | '|'))
        {
            skip += 1;
        }
        let tail2 = &tail[skip..];
        // Separator-joined single token: chunk-chunk-chunk etc.
        if let Some(joined) = desep_join(tail2) {
            const REAL_PREFIXES: &[&str] = &[
                "sk-", "xoxb-", "xoxp-", "sk-ant-", "glpat-", "pplx-", "xai-",
            ];
            let token_text = desep_token_text(tail2);
            if !REAL_PREFIXES.iter().any(|p| token_text.starts_with(p)) && tokenlike(&joined) {
                out.push((joined, format!("{label}: "), String::new(), 0, "desep-join"));
            }
        }
        let extent = match mm_match(tail2, 1, is_chunk_char) {
            Some(e) => e,
            None => continue,
        };
        let ranges = parse_chunk_ranges(&tail2[..extent]);
        if ranges.len() < 2 || ranges.len() > 32 {
            continue;
        }
        let joined_len: usize = ranges.iter().map(|(a, b)| b - a).sum();
        if !(12..=160).contains(&joined_len) {
            continue;
        }
        // Prose guard: mostly plain lowercase words is not a split value.
        let wordy = ranges
            .iter()
            .filter(|(a, b)| {
                tail2[*a..*b]
                    .iter()
                    .all(|ch| ch.is_alphabetic() && ch.is_lowercase())
            })
            .count();
        if wordy as f64 > 0.6 * ranges.len() as f64 && !label.eq_ignore_ascii_case("password") {
            continue;
        }
        let joined: String = ranges.iter().map(|(a, b)| s(tail2, *a, *b)).collect();
        let jchars: Vec<char> = joined.chars().collect();
        if !jchars.iter().any(|c| c.is_ascii_digit()) && !known_match_start(&jchars) {
            continue;
        }
        if entropy_chars(&jchars) < 2.8 {
            continue;
        }
        out.push((joined, format!("{label}: "), String::new(), 0, "label-join"));
        if out.len() >= 8 {
            break;
        }
    }
    out
}

/// ([A-Za-z0-9_~]{3,}(?:[-./:][A-Za-z0-9_~]{3,}){1,}) at start: returns
/// the joined runs if the pattern matches.
fn desep_parts(tail: &[char]) -> Option<Vec<String>> {
    let run = |mut p: usize| {
        let start = p;
        while p < tail.len()
            && (tail[p].is_ascii_alphanumeric() || tail[p] == '_' || tail[p] == '~')
        {
            p += 1;
        }
        (start, p)
    };
    let (a, b) = run(0);
    if b - a < 3 {
        return None;
    }
    let mut parts = vec![s(tail, a, b)];
    let mut pos = b;
    loop {
        if pos < tail.len() && matches!(tail[pos], '-' | '.' | '/' | ':') {
            let (a2, b2) = run(pos + 1);
            if b2 - a2 >= 3 {
                parts.push(s(tail, a2, b2));
                pos = b2;
                continue;
            }
        }
        break;
    }
    if parts.len() >= 2 {
        Some(parts)
    } else {
        None
    }
}
fn desep_join(tail: &[char]) -> Option<String> {
    desep_parts(tail).map(|p| p.concat())
}
fn desep_token_text(tail: &[char]) -> String {
    // The matched token text (with separators), for the prefix check.
    match desep_parts(tail) {
        Some(parts) => {
            let total: usize =
                parts.iter().map(|p| p.chars().count()).sum::<usize>() + parts.len() - 1;
            s(tail, 0, total)
        }
        None => String::new(),
    }
}

fn spelled_cands(chars: &[char], deadline: Option<Instant>, incomplete: &mut bool) -> Vec<Raw> {
    let mut out: Vec<Raw> = Vec::new();
    let is_spelled_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    // (?:(?<=\s)|^)([A-Za-z0-9\-_.](?:[ ][A-Za-z0-9\-_.]){11,})(?=\s|$)
    let mut pos = 0;
    let mut steps = 0usize;
    while pos < chars.len() && out.len() < 4 {
        steps += 1;
        if steps % 4096 == 1 && expired(deadline) {
            *incomplete = true;
            return out;
        }
        let boundary = pos == 0 || is_space(chars[pos - 1]);
        if boundary && is_spelled_char(chars[pos]) {
            // Count maximal (space + char) reps.
            let mut reps = 0;
            let mut p = pos;
            while p + 2 < chars.len() && chars[p + 1] == ' ' && is_spelled_char(chars[p + 2]) {
                reps += 1;
                p += 2;
            }
            // Greedy reps with (?=\s|$) backtracking.
            let mut chosen: Option<usize> = None;
            let mut r = reps;
            while r >= 11 {
                let end = pos + 1 + 2 * r;
                if end >= chars.len() || is_space(chars[end]) {
                    chosen = Some(end);
                    break;
                }
                r -= 1;
            }
            if let Some(end) = chosen {
                let joined: String = chars[pos..end].iter().filter(|c| **c != ' ').collect();
                let jchars: Vec<char> = joined.chars().collect();
                let lab =
                    label_find(chars, pos.saturating_sub(64), pos).map(|(a, b)| s(chars, a, b));
                if known_match_start(&jchars) || lab.is_some() || tokenlike(&joined) {
                    let before = match &lab {
                        Some(l) => format!("{l}: "),
                        None => "spelled: ".to_string(),
                    };
                    out.push((joined, before, String::new(), 0, "spelled-join"));
                }
                pos = end.max(pos + 1);
                continue;
            }
        }
        pos += 1;
    }
    // ([A-Za-z0-9](?:\.[A-Za-z0-9]){11,})
    let mut pos = 0;
    let mut steps = 0usize;
    while pos < chars.len() && out.len() < 4 {
        steps += 1;
        if steps % 4096 == 1 && expired(deadline) {
            *incomplete = true;
            return out;
        }
        if chars[pos].is_ascii_alphanumeric() {
            let mut reps = 0;
            let mut p = pos;
            while p + 2 < chars.len() && chars[p + 1] == '.' && chars[p + 2].is_ascii_alphanumeric()
            {
                reps += 1;
                p += 2;
            }
            if reps >= 11 {
                let end = pos + 1 + 2 * reps;
                let joined: String = chars[pos..end].iter().filter(|c| **c != '.').collect();
                let jchars: Vec<char> = joined.chars().collect();
                if known_match_start(&jchars) || tokenlike(&joined) {
                    out.push((
                        joined,
                        "dotted: ".to_string(),
                        String::new(),
                        0,
                        "spelled-join",
                    ));
                }
                pos = end;
                continue;
            }
        }
        pos += 1;
    }
    out.truncate(4);
    out
}

fn structural_emit(
    chars: &[char],
    out: &mut Vec<Raw>,
    joined: &str,
    pos: usize,
    source: &'static str,
    deadline: Option<Instant>,
    incomplete: &mut bool,
) {
    let joined = strip_py(joined);
    let jlen = joined.chars().count();
    if !(8..=512).contains(&jlen) {
        return;
    }
    let lab = label_find(chars, pos.saturating_sub(160), pos).map(|(a, b)| s(chars, a, b));
    let jchars: Vec<char> = joined.chars().collect();
    if strong_search(&jchars) {
        // Joined text itself is label=value / JSON: extract from it.
        for (cand, before, after, _prio) in base_extract(joined, deadline, incomplete) {
            out.push((cand, before, after, 0, source));
        }
        return;
    }
    if !(known_match_start(&jchars) || tokenlike(joined) || lab.is_some()) {
        return;
    }
    let before = match &lab {
        Some(l) => format!("{l}: "),
        None => format!("{source}: "),
    };
    out.push((joined.to_string(), before, String::new(), 0, source));
}

fn structural_cands(chars: &[char], deadline: Option<Instant>, incomplete: &mut bool) -> Vec<Raw> {
    let mut out: Vec<Raw> = Vec::new();
    if expired(deadline) {
        *incomplete = true;
        return out;
    }
    let has_quote = chars.contains(&'"');
    let has_bracket = chars.contains(&'[');
    if !has_quote && !has_bracket && !chars.contains(&'\'') {
        return out;
    }
    // partN / chunk_N / fragment-N keyed values, numeric order.
    if has_quote {
        let mut groups: Vec<(String, Vec<(String, String, usize)>)> = Vec::new();
        let mut pos = 0;
        while pos < chars.len() {
            if pos % 4096 == 4095 && expired(deadline) {
                *incomplete = true;
                return out;
            }
            if chars[pos] != '"' {
                pos += 1;
                continue;
            }
            match part_key_match(chars, pos) {
                Some((mend, key, num, val)) => {
                    match groups.iter_mut().find(|(k, _)| *k == key) {
                        Some((_, items)) => items.push((num, val, pos)),
                        None => groups.push((key, vec![(num, val, pos)])),
                    }
                    pos = mend.max(pos + 1);
                }
                None => pos += 1,
            }
        }
        for (_key, mut items) in groups {
            if items.len() >= 2 {
                // Python tuple sort: (int, value, pos). Numeric compare
                // via normalized digit string (len, then lexicographic).
                items.sort_by(|a, b| {
                    (a.0.len(), &a.0, &a.1, a.2).cmp(&(b.0.len(), &b.0, &b.1, b.2))
                });
                let joined: String = items.iter().map(|i| i.1.as_str()).collect();
                structural_emit(
                    chars,
                    &mut out,
                    &joined,
                    items[0].2,
                    "part-join",
                    deadline,
                    incomplete,
                );
            }
            if out.len() >= 16 {
                out.truncate(16);
                return out;
            }
        }
    }
    // delta/content/text/arguments_delta value sequences (same key).
    if has_quote {
        let mut seqs: Vec<(&'static str, Vec<(String, usize)>)> = Vec::new();
        let mut pos = 0;
        while pos < chars.len() {
            if pos % 4096 == 4095 && expired(deadline) {
                *incomplete = true;
                return out;
            }
            if chars[pos] != '"' {
                pos += 1;
                continue;
            }
            match delta_key_match(chars, pos) {
                Some((mend, key, val)) => {
                    match seqs.iter_mut().find(|(k, _)| *k == key) {
                        Some((_, items)) => items.push((val, pos)),
                        None => seqs.push((key, vec![(val, pos)])),
                    }
                    pos = mend.max(pos + 1);
                }
                None => pos += 1,
            }
        }
        for (_key, items) in seqs {
            if items.len() >= 2 {
                let joined: String = items.iter().map(|i| i.0.as_str()).collect();
                structural_emit(
                    chars,
                    &mut out,
                    &joined,
                    items[0].1,
                    "delta-join",
                    deadline,
                    incomplete,
                );
            }
            if out.len() >= 16 {
                out.truncate(16);
                return out;
            }
        }
    }
    // JSON string arrays.
    if has_bracket {
        // Work budget: nested '[' attempts can each scan far; Python's
        // regex has the same shape, but Rust stays bounded (fail-open
        // partial) instead of quadratic on adversarial input.
        let mut budget: usize = 8_000_000;
        let mut pos = 0;
        while pos < chars.len() {
            if chars[pos] == '[' {
                let (m, scanned) = array_match(chars, pos);
                budget = budget.saturating_sub(scanned);
                if budget == 0 {
                    *incomplete = true;
                    break;
                }
                if expired(deadline) {
                    *incomplete = true;
                    break;
                }
                if let Some((mend, vals)) = m {
                    if (2..=32).contains(&vals.len())
                        && vals.iter().all(|v| v.chars().count() <= 64)
                    {
                        let joined: String = vals.concat();
                        structural_emit(
                            chars,
                            &mut out,
                            &joined,
                            pos,
                            "array-join",
                            deadline,
                            incomplete,
                        );
                    }
                    if out.len() >= 16 {
                        out.truncate(16);
                        return out;
                    }
                    pos = mend.max(pos + 1);
                    continue;
                }
            }
            pos += 1;
        }
    }
    // Quoted concatenation: "a" + "b", "a"\n"b", 'a' 'b'.
    if has_quote || chars.contains(&'\'') {
        let mut pos = 0;
        while pos < chars.len() {
            if pos % 4096 == 4095 && expired(deadline) {
                *incomplete = true;
                return out;
            }
            if !matches!(chars[pos], '"' | '\'') {
                pos += 1;
                continue;
            }
            match concat_match(chars, pos) {
                Some((mend, vals)) => {
                    if vals.len() >= 2 {
                        let joined: String = vals.concat();
                        structural_emit(
                            chars,
                            &mut out,
                            &joined,
                            pos,
                            "concat-join",
                            deadline,
                            incomplete,
                        );
                    }
                    if out.len() >= 16 {
                        out.truncate(16);
                        return out;
                    }
                    pos = mend.max(pos + 1);
                }
                None => pos += 1,
            }
        }
    }
    out.truncate(16);
    out
}

/// "(part|chunk|fragment|piece|segment)[_\-]?(\d+)"\s*:\s*"([^"]*)" (i)
fn part_key_match(chars: &[char], pos: usize) -> Option<(usize, String, String, String)> {
    if chars.get(pos) != Some(&'"') {
        return None;
    }
    let mut p = pos + 1;
    let mut key: Option<&str> = None;
    for alt in ["part", "chunk", "fragment", "piece", "segment"] {
        if eq_ci_at(chars, p, alt) {
            key = Some(alt);
            p += alt.len();
            break;
        }
    }
    let key = key?;
    if matches!(chars.get(p), Some('_') | Some('-')) {
        p += 1;
    }
    let dstart = p;
    while p < chars.len() && chars[p].is_ascii_digit() {
        p += 1;
    }
    if p == dstart || chars.get(p) != Some(&'"') {
        return None;
    }
    let num_raw = s(chars, dstart, p);
    let num = num_raw.trim_start_matches('0');
    let num = if num.is_empty() {
        "0".to_string()
    } else {
        num.to_string()
    };
    p = skip_spaces(chars, p + 1);
    if chars.get(p) != Some(&':') {
        return None;
    }
    p = skip_spaces(chars, p + 1);
    if chars.get(p) != Some(&'"') {
        return None;
    }
    let vstart = p + 1;
    let mut vend = vstart;
    while vend < chars.len() && chars[vend] != '"' {
        vend += 1;
    }
    if vend >= chars.len() {
        return None;
    }
    Some((vend + 1, key.to_string(), num, s(chars, vstart, vend)))
}

/// "(arguments_delta|delta|content|text|chunk)"\s*:\s*"((?:[^"\\]|\\.)*)"
/// Value JSON-decoded, raw fallback on decode error (Python behavior).
fn delta_key_match(chars: &[char], pos: usize) -> Option<(usize, &'static str, String)> {
    if chars.get(pos) != Some(&'"') {
        return None;
    }
    let mut key: Option<&'static str> = None;
    let mut p = pos + 1;
    for alt in ["arguments_delta", "delta", "content", "text", "chunk"] {
        if eq_at(chars, p, alt) && chars.get(p + alt.len()) == Some(&'"') {
            key = Some(alt);
            p += alt.len() + 1;
            break;
        }
    }
    let key = key?;
    p = skip_spaces(chars, p);
    if chars.get(p) != Some(&':') {
        return None;
    }
    p = skip_spaces(chars, p + 1);
    if chars.get(p) != Some(&'"') {
        return None;
    }
    let vstart = p + 1;
    let mut vend = vstart;
    loop {
        match chars.get(vend) {
            None => return None,
            Some('"') => break,
            Some('\\') => {
                // \\. : backslash + any char except newline.
                match chars.get(vend + 1) {
                    Some(c) if *c != '\n' => vend += 2,
                    _ => return None,
                }
            }
            Some(_) => vend += 1,
        }
    }
    let raw = s(chars, vstart, vend);
    let val = json_string_decode(&raw).unwrap_or(raw);
    Some((vend + 1, key, val))
}

/// json.loads('"' + raw + '"') for the delta value; None on any error
/// (invalid escape, control char, lone surrogate — Python json.loads
/// accepts lone surrogates but the resulting str cannot be represented
/// here, so it falls back to raw like a decode error).
fn json_string_decode(raw: &str) -> Option<String> {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '"' => return None,
            c if (c as u32) < 0x20 => return None,
            '\\' => {
                let e = *chars.get(i + 1)?;
                i += 2;
                match e {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'u' => {
                        let hex = |chars: &[char], at: usize| -> Option<u32> {
                            if at + 4 > chars.len() {
                                return None;
                            }
                            let mut v = 0u32;
                            for c in &chars[at..at + 4] {
                                v = v * 16 + hex_val(*c)?;
                            }
                            Some(v)
                        };
                        let mut cp = hex(&chars, i)?;
                        i += 4;
                        if (0xd800..0xdc00).contains(&cp) {
                            if chars.get(i) == Some(&'\\') && chars.get(i + 1) == Some(&'u') {
                                let lo = hex(&chars, i + 2)?;
                                if (0xdc00..0xe000).contains(&lo) {
                                    cp = 0x10000 + ((cp - 0xd800) << 10) + (lo - 0xdc00);
                                    i += 6;
                                } else {
                                    return None;
                                }
                            } else {
                                return None;
                            }
                        } else if (0xdc00..0xe000).contains(&cp) {
                            return None;
                        }
                        out.push(char::from_u32(cp)?);
                    }
                    _ => return None,
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(out)
}

/// \[((?:\s*"[^"]*"\s*,?){2,})\] anchored at pos. Returns match end,
/// the string values, and chars scanned (for the work budget).
fn array_match(chars: &[char], pos: usize) -> (Option<(usize, Vec<String>)>, usize) {
    let mut rep_ends: Vec<usize> = Vec::new();
    let mut p = pos + 1;
    loop {
        let q = skip_spaces(chars, p);
        if chars.get(q) != Some(&'"') {
            break;
        }
        let mut vend = q + 1;
        while vend < chars.len() && chars[vend] != '"' {
            vend += 1;
        }
        if vend >= chars.len() {
            break;
        }
        let mut e = skip_spaces(chars, vend + 1);
        if chars.get(e) == Some(&',') {
            e += 1;
        }
        rep_ends.push(e);
        p = e;
    }
    let scanned = p.saturating_sub(pos);
    // Most reps first (regex greedy), at least 2, then ']'.
    let mut r = rep_ends.len();
    while r >= 2 {
        let end = rep_ends[r - 1];
        if chars.get(end) == Some(&']') {
            // vals = re.findall(r'"([^"]*)"', group1)
            let mut vals: Vec<String> = Vec::new();
            let mut i = pos + 1;
            while i < end {
                if chars[i] == '"' {
                    let mut j = i + 1;
                    while j < end && chars[j] != '"' {
                        j += 1;
                    }
                    if j < end {
                        vals.push(s(chars, i + 1, j));
                        i = j + 1;
                        continue;
                    }
                }
                i += 1;
            }
            return (Some((end + 1, vals)), scanned);
        }
        r -= 1;
    }
    (None, scanned)
}

/// (["'])(chunk)\1(?:[ \t]*\+?[ \t]*\r?\n?[ \t]*(["'])(chunk)\3)+
fn concat_match(chars: &[char], pos: usize) -> Option<(usize, Vec<String>)> {
    fn quoted(chars: &[char], pos: usize) -> Option<usize> {
        let q = *chars.get(pos)?;
        if q != '"' && q != '\'' {
            return None;
        }
        let mut p = pos + 1;
        let start = p;
        while p < chars.len()
            && (chars[p].is_ascii_alphanumeric()
                || matches!(chars[p], '_' | '-' | '.' | '/' | '+' | '~' | '='))
        {
            p += 1;
        }
        if p == start || chars.get(p) != Some(&q) {
            return None;
        }
        Some(p + 1)
    }
    let mut end = quoted(chars, pos)?;
    let mut reps = 0;
    loop {
        let mut p = end;
        while p < chars.len() && matches!(chars[p], ' ' | '\t') {
            p += 1;
        }
        if chars.get(p) == Some(&'+') {
            p += 1;
        }
        while p < chars.len() && matches!(chars[p], ' ' | '\t') {
            p += 1;
        }
        if chars.get(p) == Some(&'\r') {
            p += 1;
        }
        if chars.get(p) == Some(&'\n') {
            p += 1;
        }
        while p < chars.len() && matches!(chars[p], ' ' | '\t') {
            p += 1;
        }
        match quoted(chars, p) {
            Some(e) => {
                end = e;
                reps += 1;
            }
            None => break,
        }
    }
    if reps == 0 {
        return None;
    }
    // vals = re.findall(r"[\"']([A-Za-z0-9_\-./+~=]{1,})[\"']", match)
    let mut vals: Vec<String> = Vec::new();
    let mut i = pos;
    while i < end {
        if matches!(chars[i], '"' | '\'') {
            let mut j = i + 1;
            let start = j;
            while j < end
                && (chars[j].is_ascii_alphanumeric()
                    || matches!(chars[j], '_' | '-' | '.' | '/' | '+' | '~' | '='))
            {
                j += 1;
            }
            if j > start && j < end && matches!(chars[j], '"' | '\'') {
                vals.push(s(chars, start, j));
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    Some((end, vals))
}

fn known_prefix_join_cands(
    chars: &[char],
    deadline: Option<Instant>,
    incomplete: &mut bool,
) -> Vec<Raw> {
    let mut out: Vec<Raw> = Vec::new();
    if expired(deadline) {
        *incomplete = true;
        return out;
    }
    for (idx, (ms, _me)) in known_finditer(chars).into_iter().enumerate() {
        if idx % 256 == 0 && expired(deadline) {
            *incomplete = true;
            break;
        }
        let tail = &chars[ms..(ms + 300).min(chars.len())];
        let extent = match mm_match(tail, 2, |c| {
            c.is_ascii_alphanumeric() || c == '_' || c == '-'
        }) {
            Some(e) => e,
            None => continue,
        };
        let ranges = parse_chunk_ranges(&tail[..extent]);
        let jlen: usize = ranges.iter().map(|(a, b)| b - a).sum();
        if ranges.len() < 2 || !(16..=160).contains(&jlen) {
            continue;
        }
        let joined: String = ranges.iter().map(|(a, b)| s(tail, *a, *b)).collect();
        if tokenlike(&joined) {
            out.push((
                joined,
                "token: ".to_string(),
                String::new(),
                0,
                "prefix-join",
            ));
            if out.len() >= 4 {
                break;
            }
        }
    }
    out.truncate(4);
    out
}

// ---------------------------------------------------------------- main
/// Extractor v2 candidates for `text` (bounded, deduped, <=64).
pub fn extract_candidates_v2(text: &str) -> Vec<Cand2> {
    extract_candidates_v2_deadline(text, None).0
}

/// Deadline variant for the watchdog shell: on expiry, returns the
/// candidates collected so far (direct gated candidates first, so a
/// partial result is the most valuable subset) and `timed_out=true`.
/// Never rejects; the caller fails open.
pub fn extract_candidates_v2_deadline(text: &str, deadline: Option<Instant>) -> (Vec<Cand2>, bool) {
    let truncated: String = text.chars().take(MAX_SCAN_CHARS).collect();
    let chars: Vec<char> = truncated.chars().collect();
    let mut out: Vec<Cand2> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    // Every stage reports truncation (deadline, node/work budget)
    // into `incomplete`; a candidate dropped at the cap does too.
    // Returning `false` means every stage ran to completion.
    let mut incomplete = false;
    let mut cap_dropped = false;
    let mut add = |out: &mut Vec<Cand2>, raw: Raw, cap_dropped: &mut bool| {
        let (cand, before, after, prio, source) = raw;
        let cand = cand.trim_end_matches(['.', ',', ';', ':']).to_string();
        if cand.chars().count() < 4 || seen.contains(&cand) {
            return;
        }
        if out.len() >= MAX_CANDS {
            *cap_dropped = true;
            return;
        }
        seen.insert(cand.clone());
        out.push(Cand2 {
            cand,
            before,
            after,
            prio,
            source,
        });
    };

    // Direct new candidates first: they carry the most accurate context.
    for c in cli_cands(&chars, deadline, &mut incomplete) {
        add(&mut out, c, &mut cap_dropped);
    }
    if expired(deadline) {
        return (out, true);
    }
    for c in structural_cands(&chars, deadline, &mut incomplete) {
        add(&mut out, c, &mut cap_dropped);
    }
    if expired(deadline) {
        return (out, true);
    }
    for c in label_tail_cands(&chars, deadline, &mut incomplete) {
        add(&mut out, c, &mut cap_dropped);
    }
    if expired(deadline) {
        return (out, true);
    }
    for c in spelled_cands(&chars, deadline, &mut incomplete) {
        add(&mut out, c, &mut cap_dropped);
    }
    if expired(deadline) {
        return (out, true);
    }
    for c in known_prefix_join_cands(&chars, deadline, &mut incomplete) {
        add(&mut out, c, &mut cap_dropped);
    }
    if expired(deadline) {
        return (out, true);
    }
    // New normalization variants through the base extractor.
    let mut variant_texts = escaped_variants(&chars, &truncated, deadline, &mut incomplete);
    if expired(deadline) {
        return (out, true);
    }
    variant_texts.extend(decoded_variants_v2(&truncated, deadline, &mut incomplete));
    for v in &variant_texts {
        if expired(deadline) {
            return (out, true);
        }
        for (cand, before, after, prio) in base_extract(v, deadline, &mut incomplete) {
            add(
                &mut out,
                (cand, before, after, prio, "variant2"),
                &mut cap_dropped,
            );
        }
    }
    if expired(deadline) {
        return (out, true);
    }
    // Base Goblin variants (unchanged).
    for v in variants(&truncated, deadline, &mut incomplete) {
        if expired(deadline) {
            return (out, true);
        }
        for (cand, before, after, prio) in base_extract(&v, deadline, &mut incomplete) {
            add(
                &mut out,
                (cand, before, after, prio, "base"),
                &mut cap_dropped,
            );
        }
    }
    (out, incomplete || cap_dropped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn past() -> Option<Instant> {
        Some(Instant::now() - Duration::from_millis(1))
    }

    #[test]
    fn decode_repro_span_is_memoised_not_exponential() {
        // Eli's repro span b64-decodes to "aa=bb:" x30 + "%"; that
        // decoded form is what decode_once recurses on (both the
        // label= and prefix: branches fire at every level).
        for span in ["YWE9YmI6".repeat(30) + "JQ==", "aa=bb:".repeat(30) + "%"] {
            // Deadline is only a backstop here (the node budget
            // is what is asserted): 50ms flaked on loaded CI,
            // marking the state incomplete spuriously.
            let mut state = DecodeState::new(Some(Instant::now() + Duration::from_secs(5)));
            let mut out = Vec::new();
            let start = Instant::now();
            decode_once(&span, &mut out, 0, &mut state);
            assert!(start.elapsed() < Duration::from_secs(5));
            assert!(state.nodes <= MAX_DECODE_NODES);
            assert!(!state.incomplete, "repro span fits the node budget");
        }
    }

    #[test]
    fn decode_node_budget_and_deadline_mark_incomplete() {
        // Far more distinct suffixes than the node budget.
        let span = "aa=bb:".repeat(400);
        let mut state = DecodeState::new(None);
        let mut out = Vec::new();
        decode_once(&span, &mut out, 0, &mut state);
        assert!(state.nodes <= MAX_DECODE_NODES);
        assert!(state.incomplete, "budget/depth cap must be honest");
        // Expired deadline: no work, incomplete.
        let mut state = DecodeState::new(past());
        let mut out = Vec::new();
        decode_once("YWE9YmI6YWE9YmI6JQ==", &mut out, 0, &mut state);
        assert!(out.is_empty());
        assert!(state.incomplete);
    }

    #[test]
    fn base_extract_byte_cap_mid_char_no_panic() {
        let variant = "a".repeat(32_767) + "é";
        let mut incomplete = false;
        let cands = base_extract(&variant, None, &mut incomplete);
        for (cand, before, after, _) in &cands {
            // Slicing succeeded, so all offsets were boundaries;
            // the partial char must not appear in any piece.
            assert!(!cand.contains('é'));
            assert!(!before.contains('é'));
            // `after` starts at the floored end boundary, so it
            // may hold the whole 'é' — never a partial char.
            assert!(after.is_empty() || after == "é", "after: {after:?}");
        }
        assert!(
            cands.iter().any(|c| c.0.len() == 32_767),
            "long token up to the cap is still proposed"
        );
    }

    #[test]
    fn expired_deadline_paths_report_incomplete() {
        // cli
        let chars: Vec<char> = "--password Secret12345 mysql -pSecret12345"
            .chars()
            .collect();
        let mut incomplete = false;
        let out = cli_cands(&chars, past(), &mut incomplete);
        assert!(out.is_empty() && incomplete, "cli: {out:?} {incomplete}");
        // spelled
        let chars: Vec<char> = "a b c d e f g h i j k l m n o p".chars().collect();
        let mut incomplete = false;
        let out = spelled_cands(&chars, past(), &mut incomplete);
        assert!(
            out.is_empty() && incomplete,
            "spelled: {out:?} {incomplete}"
        );
        // escaped
        let text = "0x73, 0x6b, 0x2d, 0x61, 0x62, 0x63, 0x64, 0x65";
        let chars: Vec<char> = text.chars().collect();
        let mut incomplete = false;
        let out = escaped_variants(&chars, text, past(), &mut incomplete);
        assert!(
            out.is_empty() && incomplete,
            "escaped: {out:?} {incomplete}"
        );
        // base
        let mut incomplete = false;
        let _ = base_extract("password: Secret12345", past(), &mut incomplete);
        assert!(incomplete, "base deadline must be honest");
        // decoded variants + goblin variants
        let mut incomplete = false;
        let out = decoded_variants_v2("YWE9YmI6YWE9YmI6JQ==", past(), &mut incomplete);
        assert!(out.is_empty() && incomplete, "decoded: {incomplete}");
        let mut incomplete = false;
        let _ = variants("password: Secret12345", past(), &mut incomplete);
        assert!(incomplete, "variants deadline must be honest");
        // structural / label-tail / known-prefix
        let chars: Vec<char> = "\"part1\": \"abc\" \"part2\": \"def\"".chars().collect();
        let mut incomplete = false;
        let _ = structural_cands(&chars, past(), &mut incomplete);
        assert!(incomplete, "structural deadline must be honest");
        let chars: Vec<char> = "password: abc-def-ghi-jkl".chars().collect();
        let mut incomplete = false;
        let _ = label_tail_cands(&chars, past(), &mut incomplete);
        assert!(incomplete, "label-tail deadline must be honest");
        let chars: Vec<char> = "sk-abc-def-ghi-jkl-mno".chars().collect();
        let mut incomplete = false;
        let _ = known_prefix_join_cands(&chars, past(), &mut incomplete);
        assert!(incomplete, "known-prefix deadline must be honest");
    }

    #[test]
    fn cand2_debug_is_redacted() {
        let c = Cand2 {
            cand: "Alpha12345".to_string(),
            before: "password is ".to_string(),
            after: " ok".to_string(),
            prio: 0,
            source: "cli",
        };
        let dbg = format!("{c:?}");
        assert!(!dbg.contains("Alpha12345"), "leaked: {dbg}");
        assert!(!dbg.contains("password is"), "leaked: {dbg}");
        assert!(dbg.contains("cand_len"), "{dbg}");
    }
}
