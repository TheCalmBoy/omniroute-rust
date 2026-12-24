//! Original-span emission: port of harness7 `spans7.py`.
//!
//! Every candidate gets a [`SpanRecord`] locating it in the original
//! text. Trust matrix (integration-prep PLAN, logician fixes):
//! - [`SpanKind::Exact`]: value occurs verbatim; may feed support
//!   arms and masking.
//! - [`SpanKind::Recovered`]: normalized alignment found the value
//!   minus glue words (e.g. candidate `hunter2x is not the password`
//!   style joins). VETO-ONLY: may be used to *suppress* a flag
//!   (negation / hash-context checks over every occurrence), never
//!   as positive support and never as a masking span by itself.
//! - [`SpanKind::Unlocated`]: no occurrence found; rules abstain.
//!
//! All offsets are BYTE offsets into the original `&str` (Python
//! used char offsets; converted here). Occurrence identity is
//! `(start, end, value)`; a value occurring twice yields two
//! occurrences, so every-occurrence vetoes (NEG2/HASHV) can require
//! all of them to agree — one affirmed occurrence defeats a veto
//! even if another occurrence is negated (rotated-password case).

use std::collections::HashSet;
use std::fmt;
use std::time::Instant;

/// Hard cap on occurrences kept per candidate. Beyond this the
/// record is marked truncated and callers must treat
/// every-occurrence vetoes as abstain (fail-open), never as veto.
pub const MAX_OCCURRENCES: usize = 128;

const GLUE: &[&str] = &[
    "is",
    "was",
    "are",
    "were",
    "not",
    "never",
    "no",
    "longer",
    "anymore",
    "isnt",
    "wasnt",
    "equals",
    "the",
    "my",
    "our",
    "password",
    "passphrase",
    "passcode",
    "token",
    "secret",
    "credential",
    "key",
    "api",
    "isn't",
    "wasn't",
    "don't",
    "can't",
    "won't",
    "doesn't",
    "didn't",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanKind {
    Exact,
    Recovered,
    Unlocated,
}

/// What downstream arms may do with a span (PLAN trust matrix).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanTrust {
    /// Exact: may feed support and masking.
    Support,
    /// Recovered: veto checks only, never support/masking.
    VetoOnly,
    /// Unlocated: abstain.
    Abstain,
}

impl SpanKind {
    pub fn trust(self) -> SpanTrust {
        match self {
            SpanKind::Exact => SpanTrust::Support,
            SpanKind::Recovered => SpanTrust::VetoOnly,
            SpanKind::Unlocated => SpanTrust::Abstain,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Occurrence {
    /// Byte offset into the original text.
    pub start: usize,
    /// Byte offset (exclusive) into the original text.
    pub end: usize,
    /// The verbatim text at `original[start..end]`. For exact
    /// occurrences this is the (stripped) candidate; for recovered
    /// occurrences it is the non-glue run found in the original,
    /// which may differ from the candidate string.
    pub value: String,
}

/// Redacted: occurrence values are potential plaintext secrets
/// and must never reach logs via `Debug`. Offsets + length only.
impl fmt::Debug for Occurrence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Occurrence")
            .field("start", &self.start)
            .field("end", &self.end)
            .field("value_len", &self.value.chars().count())
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpanRecord {
    pub kind: SpanKind,
    pub occurrences: Vec<Occurrence>,
    /// Recovered alignment consumed at least one glue token.
    pub glue: bool,
    /// Occurrence cap or deadline hit: occurrence list may be
    /// incomplete, so every-occurrence vetoes must abstain.
    pub truncated: bool,
}

impl SpanRecord {
    fn unlocated() -> Self {
        SpanRecord {
            kind: SpanKind::Unlocated,
            occurrences: Vec::new(),
            glue: false,
            truncated: false,
        }
    }
}

/// Python `_strip` for span lookup: strip whitespace, then
/// backtick/quote chars, then trailing `.,;:`, then quotes again.
fn strip_candidate(v: &str) -> &str {
    let v = v.trim();
    let v = v.trim_matches(['`', '"', '\'']);
    let v = v.trim_end_matches(['.', ',', ';', ':']);
    v.trim_matches(['`', '"', '\''])
}

/// Locate `candidate` in `original` (already bounded to the scan
/// window by the caller). Never panics; deadline expiry returns
/// what was found so far with `truncated = true`, or unlocated.
pub fn span_record(candidate: &str, original: &str, deadline: Option<Instant>) -> SpanRecord {
    let v = strip_candidate(candidate);
    if original.is_empty() || v.is_empty() || v.chars().count() > 512 {
        return SpanRecord::unlocated();
    }
    // Exact occurrences, overlapping allowed (Python: start = i + 1
    // in chars; here advance one char past each hit start).
    let mut occ: Vec<Occurrence> = Vec::new();
    let mut truncated = false;
    let mut from = 0usize;
    let mut hits = 0usize;
    while from <= original.len() {
        if hits.is_multiple_of(64) && expired(deadline) {
            truncated = true;
            break;
        }
        let Some(rel) = original[from..].find(v) else {
            break;
        };
        hits += 1;
        let i = from + rel;
        if occ.len() >= MAX_OCCURRENCES {
            truncated = true;
            break;
        }
        occ.push(Occurrence {
            start: i,
            end: i + v.len(),
            value: v.to_string(),
        });
        from = i + original[i..].chars().next().map_or(1, char::len_utf8);
        if from > original.len() {
            break;
        }
    }
    if !occ.is_empty() {
        return SpanRecord {
            kind: SpanKind::Exact,
            occurrences: occ,
            glue: false,
            truncated,
        };
    }
    recovered(v, original, deadline)
}

fn expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|d| Instant::now() >= d)
}

/// Normalized-alignment recovery (spans7): alnum-lowercase stream
/// of the original, find the candidate's alnum-lowercase form,
/// then take the contiguous non-glue token run inside the aligned
/// span as the occurrence value.
fn recovered(v: &str, original: &str, deadline: Option<Instant>) -> SpanRecord {
    if expired(deadline) {
        let mut r = SpanRecord::unlocated();
        r.truncated = true;
        return r;
    }
    let nv: String = v
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    if nv.chars().count() < 4 {
        return SpanRecord::unlocated();
    }
    // norm stream + map norm char pos -> (byte start, byte end) in original.
    let mut norm = String::new();
    let mut idx: Vec<(usize, usize)> = Vec::new();
    for (n, (b, ch)) in original.char_indices().enumerate() {
        if n % 4096 == 4095 && expired(deadline) {
            let mut r = SpanRecord::unlocated();
            r.truncated = true;
            return r;
        }
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                norm.push(lc);
                idx.push((b, b + ch.len_utf8()));
            }
        }
    }
    // char index of each norm byte offset, for find() results.
    let norm_char_of_byte: Vec<usize> = {
        let mut m = vec![0usize; norm.len() + 1];
        for (ci, (b, _)) in norm.char_indices().enumerate() {
            m[b] = ci;
        }
        m[norm.len()] = idx.len();
        m
    };
    let nv_chars = nv.chars().count();
    let mut occ: Vec<Occurrence> = Vec::new();
    let mut seen: HashSet<(usize, usize, String)> = HashSet::new();
    let mut glue_any = false;
    let mut truncated = false;
    let mut from = 0usize;
    let mut iters = 0usize;
    while from <= norm.len() {
        iters += 1;
        if iters % 64 == 1 && expired(deadline) {
            truncated = true;
            break;
        }
        let Some(rel) = norm[from..].find(&nv) else {
            break;
        };
        let j_byte = from + rel;
        let j = norm_char_of_byte[j_byte];
        from = j_byte + norm[j_byte..].chars().next().map_or(1, char::len_utf8);
        if j + nv_chars > idx.len() {
            continue;
        }
        let o_start = idx[j].0;
        let o_end = idx[j + nv_chars - 1].1;
        let span_text = &original[o_start..o_end];
        let toks = tokens(span_text, o_start);
        if toks.is_empty() {
            continue;
        }
        let non_glue: Vec<&(usize, usize, String)> = toks
            .iter()
            .filter(|t| !GLUE.contains(&t.2.to_lowercase().as_str()))
            .collect();
        if non_glue.is_empty() {
            continue;
        }
        let (vs, ve) = (non_glue[0].0, non_glue[non_glue.len() - 1].1);
        let val = &original[vs..ve];
        let val_norm: String = val
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();
        if !nv.contains(&val_norm) {
            continue;
        }
        if non_glue.len() == toks.len() && toks.len() == 1 {
            continue; // would have been exact
        }
        glue_any = glue_any || non_glue.len() < toks.len();
        if seen.insert((vs, ve, val.to_string())) {
            if occ.len() >= MAX_OCCURRENCES {
                truncated = true;
                break;
            }
            occ.push(Occurrence {
                start: vs,
                end: ve,
                value: val.to_string(),
            });
        }
    }
    if occ.is_empty() {
        let mut r = SpanRecord::unlocated();
        r.truncated = truncated;
        return r;
    }
    occ.sort_by(|a, b| (a.start, a.end, &a.value).cmp(&(b.start, b.end, &b.value)));
    SpanRecord {
        kind: SpanKind::Recovered,
        occurrences: occ,
        glue: glue_any,
        truncated,
    }
}

/// spans7 TOKEN = `[A-Za-z]+(?:'[A-Za-z]+)?|[0-9]+`, returning
/// (byte_start, byte_end, text) with `base` added to offsets.
fn tokens(text: &str, base: usize) -> Vec<(usize, usize, String)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i].1;
        if c.is_ascii_alphabetic() {
            let start = i;
            while i < chars.len() && chars[i].1.is_ascii_alphabetic() {
                i += 1;
            }
            // optional '[A-Za-z]+
            if i + 1 < chars.len() && chars[i].1 == '\'' && chars[i + 1].1.is_ascii_alphabetic() {
                i += 1;
                while i < chars.len() && chars[i].1.is_ascii_alphabetic() {
                    i += 1;
                }
            }
            let (bs, be) = span_bytes(text, &chars, start, i);
            out.push((base + bs, base + be, text[bs..be].to_string()));
        } else if c.is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].1.is_ascii_digit() {
                i += 1;
            }
            let (bs, be) = span_bytes(text, &chars, start, i);
            out.push((base + bs, base + be, text[bs..be].to_string()));
        } else {
            i += 1;
        }
    }
    out
}

fn span_bytes(text: &str, chars: &[(usize, char)], start: usize, end: usize) -> (usize, usize) {
    let bs = chars[start].0;
    let be = if end < chars.len() {
        chars[end].0
    } else {
        text.len()
    };
    (bs, be)
}

/// True original context per occurrence: (before, value, after)
/// with Python char windows (160 before / 80 after by default).
pub fn contexts(
    rec: &SpanRecord,
    original: &str,
    before_n: usize,
    after_n: usize,
) -> Vec<(String, String, String)> {
    rec.occurrences
        .iter()
        .map(|o| {
            // Occurrence offsets are public fields: a caller-built
            // record may point mid-char or past the end. Clamp to
            // char boundaries instead of panicking on the slice.
            let start = floor_boundary(original, o.start);
            let end = ceil_boundary(original, o.end);
            let before: String = original[..start]
                .chars()
                .rev()
                .take(before_n)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let after: String = original[end..].chars().take(after_n).collect();
            (before, o.value.clone(), after)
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
