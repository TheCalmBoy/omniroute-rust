//! Secret detector core, slices S1a+S1b+S1c: candidate extraction +
//! span emission + int8 pair model/F2 shell + arms/decide7 +
//! tiered locator. UNWIRED — nothing in the request path calls
//! this yet (S2 wiring is a separate slice; see integration-prep
//! PLAN). Fail-open by construction: detection never rejects
//! text, it only proposes accepted/protected spans.
//!
//! Wiring contract: call [`detect_spans`] only. The arms,
//! locator, shell and spans submodules are crate-private
//! implementation; their individual entry points do not carry
//! the composed guarantees (value caps, protected-span
//! subtraction, outcome classification, deadline handling)
//! that `detect_spans` enforces.
//!
//! Pipeline (mirrors the confirmed harness7 candidate generation):
//! extractor v3 (`extractor3.py` on extractor v2, vendored Rust
//! port in `extractor2.rs` + Goblin base in `base.rs`) unioned
//! with prose2 / vf / sql / fallback extractors
//! (`build_union.py` order), deduped, capped, then each candidate
//! located in the original text (`spans7.py` -> `spans.rs`) as
//! exact / recovered (veto-only) / unlocated (abstain).
//!
//! Bounds: first 32768 chars scanned, at most 64 candidates,
//! optional deadline. `Budget` values above those ceilings are
//! clamped down; a zero candidate budget yields no candidates
//! (not even the dummy). Deadline/cap expiry returns the partial
//! result with `incomplete = true`; the caller proceeds with what
//! it has (never rejects). The build_union dummy candidate is
//! always `SpanKind::Unlocated` (abstain), never exact/support.
//! `Debug` on candidate/extraction/occurrence types is redacted
//! (lengths only, no plaintext). No unsafe, no new dependencies,
//! hand-rolled scanners (no regex crate).
//!
//! Deliberate deviations from the Python harness, all counted in
//! parity measurement rather than hidden:
//! - Union extras are capped at 64 total candidates; Python
//!   `build_union.py` appends extras past the v3 cap of 64.
//! - Span offsets are byte offsets (Python: char offsets).
//! - Occurrences per candidate cap at `spans::MAX_OCCURRENCES`
//!   with `truncated` marking (Python: unbounded).
//! - The dummy candidate's span is forced unlocated (Python
//!   `spans7.py` locates its token exactly); span parity differs
//!   on dummy rows by design, candidate tuples do not.

#[allow(dead_code)]
pub(crate) mod arms;
#[allow(dead_code, clippy::all)]
mod base;
#[allow(dead_code)]
mod extractor;
#[allow(dead_code, clippy::all)]
mod extractor2;
#[allow(dead_code)]
pub(crate) mod locator;
#[allow(dead_code)]
pub mod model;
#[allow(dead_code)]
pub(crate) mod shell;
#[allow(dead_code)]
pub(crate) mod spans;
#[allow(dead_code)]
mod union;

use std::collections::HashSet;
use std::fmt;
use std::time::Instant;

pub use arms::ArmOutcome;
pub use spans::{Occurrence, SpanKind, SpanRecord, SpanTrust};

pub const MAX_SCAN_CHARS: usize = 32_768;
pub const MAX_CANDIDATES: usize = 64;

#[derive(Clone, Copy, Debug)]
pub struct Budget {
    pub max_chars: usize,
    pub max_candidates: usize,
    pub deadline: Option<Instant>,
}

impl Default for Budget {
    fn default() -> Self {
        Budget {
            max_chars: MAX_SCAN_CHARS,
            max_candidates: MAX_CANDIDATES,
            deadline: None,
        }
    }
}

impl Budget {
    /// Hard caps are not caller-negotiable: a budget asking for
    /// more than the scan/candidate ceilings is clamped down to
    /// them (never up). Zero is honoured as zero.
    fn clamped(self) -> Budget {
        Budget {
            max_chars: self.max_chars.min(MAX_SCAN_CHARS),
            max_candidates: self.max_candidates.min(MAX_CANDIDATES),
            deadline: self.deadline,
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct Candidate {
    pub value: String,
    pub before: String,
    pub after: String,
    pub prio: i64,
    pub source: &'static str,
    pub span: SpanRecord,
}

/// Redacted: candidate values and context windows are potential
/// plaintext secrets and must never reach logs via `Debug`.
/// Lengths (chars) only; `SpanRecord`/`Occurrence` redact too.
impl fmt::Debug for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Candidate")
            .field("value_len", &self.value.chars().count())
            .field("before_len", &self.before.chars().count())
            .field("after_len", &self.after.chars().count())
            .field("prio", &self.prio)
            .field("source", &self.source)
            .field("span", &self.span)
            .finish()
    }
}

#[derive(Clone, Default)]
pub struct Extraction {
    pub candidates: Vec<Candidate>,
    /// Deadline or a cap was hit; result may be partial.
    pub incomplete: bool,
    /// True when the only candidate is the build_union dummy
    /// (no extractor found anything). The dummy's span is always
    /// `SpanKind::Unlocated` (abstain), never exact/support.
    pub dummy: bool,
}

/// Redacted: see `Candidate`'s `Debug`.
impl fmt::Debug for Extraction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Extraction")
            .field("candidates", &self.candidates)
            .field("incomplete", &self.incomplete)
            .field("dummy", &self.dummy)
            .finish()
    }
}

type Raw = extractor::RawCand;

/// Extractor v3 only (no union extras), Python
/// `extract_candidates_v3` order: direct v3 candidates first,
/// then v2 base, dedup first-wins by value, cap, suppress,
/// ctx_scope. Span records are attached against the bounded text.
pub fn extract_v3(text: &str, budget: Budget) -> Extraction {
    let budget = budget.clamped();
    if budget.max_candidates == 0 {
        // Zero budget: no candidates, no dummy, cap-hit honesty.
        return Extraction {
            candidates: Vec::new(),
            incomplete: true,
            dummy: false,
        };
    }
    let (bounded, truncated) = bounded_text(text, budget);
    let (raw, incomplete) = extract_v3_raw(&bounded, budget);
    finish(raw, &bounded, budget, incomplete || truncated, false)
}

/// First `budget.max_chars` chars, plus whether anything was cut
/// (a cut scan window is a partial result: `incomplete`).
fn bounded_text(text: &str, budget: Budget) -> (String, bool) {
    let mut chars = text.chars();
    let bounded: String = chars.by_ref().take(budget.max_chars).collect();
    let truncated = chars.next().is_some();
    (bounded, truncated)
}

/// Full S1a surface: v3 + union extras (prose2, vf, sql,
/// fallback), dedup by (value, before, after) for extras as in
/// `build_union.py`, dummy candidate when nothing was found.
pub fn extract_union(text: &str, budget: Budget) -> Extraction {
    let budget = budget.clamped();
    if budget.max_candidates == 0 {
        // Zero budget: no candidates, no dummy, cap-hit honesty.
        return Extraction {
            candidates: Vec::new(),
            incomplete: true,
            dummy: false,
        };
    }
    let (bounded, truncated) = bounded_text(text, budget);
    let (mut raw, mut incomplete) = extract_v3_raw(&bounded, budget);
    incomplete |= truncated;
    let mut scan = extractor::Scan::new(&bounded, budget.deadline);
    let mut seen: HashSet<(String, String, String)> = raw
        .iter()
        .map(|c| (c.0.clone(), c.1.clone(), c.2.clone()))
        .collect();
    let extras = [
        union::extract_prose2(&mut scan),
        union::extract_vf(&mut scan),
        union::extract_sql(&mut scan),
        union::extract_fallback_url(&mut scan),
    ];
    incomplete |= scan.incomplete;
    for extra in extras {
        for c in extra {
            if raw.len() >= budget.max_candidates {
                incomplete = true;
                break;
            }
            if seen.insert((c.0.clone(), c.1.clone(), c.2.clone())) {
                raw.push(c);
            }
        }
    }
    let mut dummy = false;
    if raw.is_empty() {
        // max_candidates >= 1 here (zero returned early above),
        // so the dummy fits the budget.
        dummy = true;
        raw.push(dummy_candidate(&bounded));
    }
    finish(raw, &bounded, budget, incomplete, dummy)
}

fn extract_v3_raw(bounded: &str, budget: Budget) -> (Vec<Raw>, bool) {
    // Extras first (cheap, accurate context), then the v2 base;
    // merge order is extra+base either way, so a deadline spent
    // in the base cannot starve the direct candidates.
    let mut scan = extractor::Scan::new(bounded, budget.deadline);
    let mut extra = extractor::prose_pw(&mut scan);
    extra.extend(extractor::labels(&mut scan));
    let mut incomplete = scan.incomplete;
    let (base, base_incomplete) =
        extractor2::extract_candidates_v2_deadline(bounded, budget.deadline);
    incomplete |= base_incomplete;
    let base_raw: Vec<Raw> = base
        .into_iter()
        .map(|c| (c.cand, c.before, c.after, c.prio, c.source))
        .collect();
    // span_ext sees base + extra-so-far, as in Python.
    let mut span_input: Vec<Raw> = base_raw.clone();
    span_input.extend(extra.iter().cloned());
    let mut scan2 = extractor::Scan::new(bounded, budget.deadline);
    extra.extend(extractor::span_ext(&mut scan2, &span_input));
    incomplete |= scan2.incomplete;

    let mut out: Vec<Raw> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (cand, before, after, prio, src) in extra.into_iter().chain(base_raw) {
        let cand = cand.trim_end_matches(['.', ',', ';', ':']).to_string();
        if cand.chars().count() < 4 || seen.contains(&cand) {
            continue;
        }
        if out.len() >= budget.max_candidates {
            incomplete = true;
            break;
        }
        seen.insert(cand.clone());
        out.push((cand, before, after, prio, src));
    }
    let out = extractor::ctx_scope(extractor::suppress(out));
    (out, incomplete)
}

fn dummy_candidate(bounded: &str) -> Raw {
    // build_union.py: longest [A-Za-z0-9_\-\.+/~=]{4,} token in
    // the first 4096 chars, truncated to 96, else "x".
    let head: Vec<char> = bounded.chars().take(4096).collect();
    let mut best: Vec<char> = Vec::new();
    let mut cur: Vec<char> = Vec::new();
    for c in head.iter().chain(std::iter::once(&' ')) {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '/' | '~' | '=') {
            cur.push(*c);
        } else {
            if cur.len() >= 4 && cur.len() > best.len() {
                best = cur.clone();
            }
            cur.clear();
        }
    }
    let value: String = if best.is_empty() {
        "x".to_string()
    } else {
        best.into_iter().take(96).collect()
    };
    (value, String::new(), String::new(), 2, "dummy")
}

fn finish(
    raw: Vec<Raw>,
    bounded: &str,
    budget: Budget,
    mut incomplete: bool,
    dummy: bool,
) -> Extraction {
    let mut candidates = Vec::with_capacity(raw.len());
    for (value, before, after, prio, source) in raw {
        // The dummy is a placeholder for "nothing found", not a
        // located secret: even though its token occurs verbatim
        // in the text, it must stay Unlocated/abstain so no
        // downstream arm can treat it as exact support/masking.
        let span = if dummy {
            SpanRecord {
                kind: SpanKind::Unlocated,
                occurrences: Vec::new(),
                glue: false,
                truncated: false,
            }
        } else if budget.deadline.is_some_and(|d| Instant::now() >= d) {
            incomplete = true;
            SpanRecord {
                kind: SpanKind::Unlocated,
                occurrences: Vec::new(),
                glue: false,
                truncated: true,
            }
        } else {
            spans::span_record(&value, bounded, budget.deadline)
        };
        if span.truncated {
            incomplete = true;
        }
        candidates.push(Candidate {
            value,
            before,
            after,
            prio,
            source,
            span,
        });
    }
    Extraction {
        candidates,
        incomplete,
        dummy,
    }
}

// ------------------------------------------------------------------
// S1c: decide7 over union candidates + tiered locator recheck.
// ------------------------------------------------------------------

/// One accepted masking span. `secret` is the canonical candidate
/// value (locator decoded/joined forms map back to it); byte span
/// into the original text.
#[derive(Clone, PartialEq)]
pub struct AcceptedSpan {
    pub start: usize,
    pub end: usize,
    pub secret: String,
    pub kind: &'static str,
    pub accepted_by: &'static str,
}

/// Per-candidate decision record (observability / parity; carries
/// no candidate text beyond what the caller already holds).
#[derive(Clone)]
pub struct CandidateDecision {
    pub value: String,
    pub source: &'static str,
    pub nn: Option<f32>,
    pub accepted: bool,
    pub accepted_by: Option<&'static str>,
    pub hard_protect: Option<&'static str>,
    /// Composed outcome class: a hard veto stays distinct from
    /// fail-open (no usable score) and from not-flagged, so wiring
    /// never has to infer it from `accepted_by`/`nn` alone.
    pub outcome: ArmOutcome,
}

#[derive(Clone, Default)]
pub struct DetectorOutcome {
    pub accepted: Vec<AcceptedSpan>,
    /// V hard-protect byte spans; wiring must not mask these.
    pub protected: Vec<(usize, usize)>,
    pub decisions: Vec<CandidateDecision>,
    /// Deadline/cap hit somewhere; outcome may be partial.
    /// Wiring proceeds with what it has (fail-open, never reject).
    pub incomplete: bool,
}

// Debug never prints secret/candidate values (lengths only).
impl std::fmt::Debug for AcceptedSpan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcceptedSpan")
            .field("start", &self.start)
            .field("end", &self.end)
            .field("secret_len", &self.secret.len())
            .field("kind", &self.kind)
            .field("accepted_by", &self.accepted_by)
            .finish()
    }
}
impl std::fmt::Debug for CandidateDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CandidateDecision")
            .field("value_len", &self.value.len())
            .field("source", &self.source)
            .field("nn", &self.nn)
            .field("accepted", &self.accepted)
            .field("accepted_by", &self.accepted_by)
            .field("hard_protect", &self.hard_protect)
            .field("outcome", &self.outcome)
            .finish()
    }
}
impl std::fmt::Debug for DetectorOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DetectorOutcome")
            .field("accepted", &self.accepted)
            .field("protected", &self.protected)
            .field("decisions", &self.decisions)
            .field("incomplete", &self.incomplete)
            .finish()
    }
}

/// Hard cap on accepted masking spans per `detect_spans` call.
/// Hitting it sets `incomplete` (partial masking, reported,
/// never silent) instead of cloning unbounded spans.
pub const MAX_ACCEPTED_SPANS: usize = 2048;

/// Merge overlapping/adjacent protected spans into disjoint
/// intervals sorted by start (ends then increase too), so
/// overlap lookup is a binary search, not a linear scan per
/// accepted range.
fn merge_protected(protected: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(protected.len());
    for &(s, e) in protected {
        if s >= e {
            continue;
        }
        match merged.last_mut() {
            Some((_, pe)) if s <= *pe => *pe = (*pe).max(e),
            _ => merged.push((s, e)),
        }
    }
    merged
}

/// Subtract merged protected intervals from `[start, end)`,
/// returning the surviving remainder subranges. A range that
/// partially overlaps a protected span keeps its unprotected
/// remainder (masking the secret fragments around the
/// protected island) instead of being dropped whole, which
/// would leak those fragments.
fn subtract_protected(merged: &[(usize, usize)], start: usize, end: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if start >= end {
        return out;
    }
    // First interval that could overlap: ends are increasing
    // in the merged list, so binary-search past intervals
    // ending at or before `start`.
    let first = merged.partition_point(|&(_, pe)| pe <= start);
    let mut cur = start;
    for &(ps, pe) in &merged[first..] {
        if ps >= end {
            break;
        }
        if ps > cur {
            out.push((cur, ps.min(end)));
        }
        cur = cur.max(pe);
        if cur >= end {
            return out;
        }
    }
    if cur < end {
        out.push((cur, end));
    }
    out
}

/// Full detector: extract union candidates, score with the int8
/// pair, decide7, then locate accepted values with the tiered
/// locator (rechecked on union candidates: the V-protected
/// parts of a range are subtracted and the unprotected
/// remainder is masked; an accepted candidate with no
/// surviving locator range contributes no masking span — recovered
/// spans are veto-only and unlocated candidates abstain, so
/// masking never rests on them alone). Accepted spans cap at
/// [`MAX_ACCEPTED_SPANS`]. Corrupt model / deadline expiry
/// yields an empty/partial outcome (`incomplete = true`;
/// `decisions` may then be partial too), never an error.
pub fn detect_spans(text: &str, budget: Budget) -> DetectorOutcome {
    // Same hard caps as extraction: an over-ceiling budget must
    // not widen the scan window (or the allocation) here either.
    let budget = budget.clamped();
    let (bounded, truncated) = bounded_text(text, budget);
    let ex = extract_union(&bounded, budget);
    let mut outcome = DetectorOutcome {
        incomplete: ex.incomplete || truncated,
        ..Default::default()
    };
    if ex.dummy {
        // Nothing found: the dummy candidate is Unlocated/abstain
        // by construction and is never scored, decided, or masked.
        return outcome;
    }
    let cands: Vec<(&str, &str, &str)> = ex
        .candidates
        .iter()
        .map(|c| (c.value.as_str(), c.before.as_str(), c.after.as_str()))
        .collect();
    let scores = model::pair_prob_batch(&cands, budget.deadline);
    let mut accepted_cands: Vec<(&Candidate, &'static str)> = Vec::new();
    for (cand, nn) in ex.candidates.iter().zip(scores.iter()) {
        if budget.deadline.is_some_and(|d| Instant::now() >= d) {
            // Deadline spent: stop deciding (each decide scans
            // contexts/query forms) and report partial instead
            // of running every remaining candidate past it.
            outcome.incomplete = true;
            break;
        }
        let decision = arms::decide7_at(cand, *nn, &bounded);
        if decision.hard_protect.is_some() {
            // Protected spans: exact occurrences only (identity is
            // (span, value)); recovered/unlocated contribute none.
            if cand.span.kind == SpanKind::Exact {
                for occ in &cand.span.occurrences {
                    outcome.protected.push((occ.start, occ.end));
                }
            }
            if cand.span.truncated {
                outcome.incomplete = true;
            }
        }
        if decision.accepted {
            if let Some(by) = decision.accepted_by {
                accepted_cands.push((cand, by));
            }
        }
        outcome.decisions.push(CandidateDecision {
            value: cand.value.clone(),
            source: cand.source,
            nn: *nn,
            accepted: decision.accepted,
            accepted_by: decision.accepted_by,
            hard_protect: decision.hard_protect,
            outcome: decision.outcome(*nn),
        });
    }
    outcome.protected.sort_unstable();
    outcome.protected.dedup();
    // Disjoint merged copy for binary-search overlap lookup;
    // `outcome.protected` keeps the exact occurrence spans.
    let protected_merged = merge_protected(&outcome.protected);
    // Locator recheck on accepted union candidates, shared index.
    let mut locator = locator::Locator::new(&bounded);
    'accepted: for (cand, by) in accepted_cands {
        if budget.deadline.is_some_and(|d| Instant::now() >= d) {
            outcome.incomplete = true;
            break;
        }
        let canonical = arms::strip(&cand.value);
        if canonical.is_empty() || canonical.chars().count() > locator::MAX_VALUE_CHARS {
            outcome.incomplete = true;
            continue;
        }
        let located = locator.locate(canonical, budget.deadline);
        outcome.incomplete |= located.incomplete;
        for (start, end) in located.ranges {
            // Mask the unprotected remainder of the range;
            // only a fully protected range contributes nothing.
            for (start, end) in subtract_protected(&protected_merged, start, end) {
                if outcome.accepted.len() >= MAX_ACCEPTED_SPANS {
                    outcome.incomplete = true;
                    break 'accepted;
                }
                outcome.accepted.push(AcceptedSpan {
                    start,
                    end,
                    secret: canonical.to_string(),
                    kind: "detector",
                    accepted_by: by,
                });
            }
        }
    }
    outcome
        .accepted
        .sort_by(|a, b| (a.start, a.end, &a.secret).cmp(&(b.start, b.end, &b.secret)));
    outcome.accepted.dedup();
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(text: &str) -> Vec<String> {
        extract_union(text, Budget::default())
            .candidates
            .into_iter()
            .map(|c| c.value)
            .collect()
    }

    fn find<'a>(ex: &'a Extraction, value: &str) -> Option<&'a Candidate> {
        ex.candidates.iter().find(|c| c.value == value)
    }

    // ---- synthetic golden corpus (no real secrets) ----
    // (text, candidate value that must be proposed, source family
    //  prefix that must propose it or "" for any)
    const GOLDEN: &[(&str, &str, &str)] = &[
        (
            "the wifi password is Tr0pic!Thunder9",
            "Tr0pic!Thunder9",
            "prose",
        ),
        ("password: correct-horse-42", "correct-horse-42", ""),
        (
            "api_key = \"sk-test-0000111122223333\"",
            "sk-test-0000111122223333",
            "",
        ),
        ("use \"BlueMango77\" as the password", "BlueMango77", ""),
        ("\"BlueMango77\" is the password", "BlueMango77", ""),
        ("x-api-key: hdrvalue98765", "hdrvalue98765", "label3"),
        (
            "https://svc:UrlPassw0rd99@db.internal/app",
            "UrlPassw0rd99",
            "",
        ),
        (
            "https://db.internal/app?api_key=QueryVal12345&x=1",
            "QueryVal12345",
            "",
        ),
        ("IDENTIFIED BY 'SqlPassw0rd!'", "SqlPassw0rd!", "sql"),
        ("backup codes: 1234-5678, 9012-3456", "1234-5678", "label3"),
        ("<password>XmlPass123</password>", "XmlPass123", "label3"),
        (
            "Authorization: Token tokvalue12345",
            "tokvalue12345",
            "label3",
        ),
        (
            "Cookie: sessionid=sessvalue12345; Path=/",
            "sessvalue12345",
            "label3",
        ),
        (
            "openssl enc -pass:OsslPass123 -aes256",
            "OsslPass123",
            "label3",
        ),
        (
            "the password for the vault is VaultPass99",
            "VaultPass99",
            "",
        ),
        (
            "secret = process.env.MY_SECRET || \"Fallback99x\"",
            "Fallback99x",
            "",
        ),
        (
            "-----BEGIN RSA PRIVATE KEY-----",
            "-----BEGIN RSA PRIVATE KEY-----",
            "pem3",
        ),
        ("psk: WifiPsk12345", "WifiPsk12345", "label3"),
        ("totp: 123456", "123456", "label3"),
        ("my password is still SamePass123", "SamePass123", ""),
    ];

    #[test]
    fn golden_corpus_candidates_proposed() {
        for (text, value, _src) in GOLDEN {
            let vals = values(text);
            assert!(
                vals.iter().any(|v| v == value),
                "golden miss: {text:?} should propose {value:?}, got {vals:?}"
            );
        }
    }

    #[test]
    fn golden_exact_spans_are_byte_accurate() {
        for (text, value, _src) in GOLDEN {
            let ex = extract_union(text, Budget::default());
            if let Some(c) = find(&ex, value) {
                if c.span.kind == SpanKind::Exact {
                    assert!(!c.span.occurrences.is_empty());
                    for occ in &c.span.occurrences {
                        assert_eq!(&text[occ.start..occ.end], occ.value);
                        assert_eq!(occ.value, *value);
                    }
                }
            }
        }
    }

    #[test]
    fn occurrence_identity_two_occurrences() {
        // Same value twice: two occurrences, distinct identity.
        let text = "password is Alpha12345 and again password is Alpha12345";
        let ex = extract_union(text, Budget::default());
        let c = find(&ex, "Alpha12345").expect("candidate");
        assert_eq!(c.span.kind, SpanKind::Exact);
        assert_eq!(c.span.occurrences.len(), 2);
        assert_ne!(c.span.occurrences[0].start, c.span.occurrences[1].start);
        for occ in &c.span.occurrences {
            assert_eq!(&text[occ.start..occ.end], "Alpha12345");
        }
    }

    #[test]
    fn rotated_negated_plus_affirmed_keeps_both_occurrences() {
        // NEG2 semantics depend on this: one negated occurrence and
        // one affirmed occurrence of the same value must BOTH be
        // emitted, so an every-occurrence veto cannot fire.
        let text = "the password is not OldPass123 anymore; \
                    the password is OldPass123 for the backup box";
        let ex = extract_union(text, Budget::default());
        let c = find(&ex, "OldPass123").expect("candidate");
        assert_eq!(c.span.kind, SpanKind::Exact);
        assert_eq!(
            c.span.occurrences.len(),
            2,
            "both occurrences must be present: {:?}",
            c.span.occurrences
        );
        let ctx = spans::contexts(&c.span, text, 160, 80);
        assert!(ctx[0].0.contains("is not"), "first negated: {:?}", ctx[0].0);
        assert!(
            ctx[1].0.trim_end().ends_with("the password is"),
            "second affirmed: {:?}",
            ctx[1].0
        );
    }

    #[test]
    fn unicode_byte_spans() {
        // Multi-byte chars before the value: byte offsets must
        // slice the original correctly.
        let text = "🔐 café — le mot: password is Ünïcode-Pass99 ok";
        let ex = extract_union(text, Budget::default());
        let c = ex
            .candidates
            .iter()
            .find(|c| c.value.contains("code-Pass99"))
            .expect("candidate");
        assert_eq!(c.span.kind, SpanKind::Exact);
        for occ in &c.span.occurrences {
            assert_eq!(&text[occ.start..occ.end], occ.value);
        }
        // Direct span_record check with a known byte offset.
        let rec = spans::span_record("Ünïcode-Pass99", text, None);
        assert_eq!(rec.kind, SpanKind::Exact);
        let occ = &rec.occurrences[0];
        assert_eq!(&text[occ.start..occ.end], "Ünïcode-Pass99");
        assert_eq!(occ.start, text.find("Ünïcode-Pass99").unwrap());
    }

    #[test]
    fn recovered_span_is_veto_only() {
        // Candidate with glue words joined in: normalized recovery
        // finds the non-glue run; trust must be veto-only.
        let text = "password: Hunter2x ok";
        let rec = spans::span_record("password Hunter2x", text, None);
        assert_eq!(rec.kind, SpanKind::Recovered);
        assert_eq!(rec.kind.trust(), SpanTrust::VetoOnly);
        assert!(rec.glue);
        assert_eq!(rec.occurrences.len(), 1);
        assert_eq!(rec.occurrences[0].value, "Hunter2x");
        assert_eq!(
            &text[rec.occurrences[0].start..rec.occurrences[0].end],
            "Hunter2x"
        );
    }

    #[test]
    fn unlocated_abstains() {
        let rec = spans::span_record("NoSuchValue123", "plain prose here", None);
        assert_eq!(rec.kind, SpanKind::Unlocated);
        assert_eq!(rec.kind.trust(), SpanTrust::Abstain);
        assert!(rec.occurrences.is_empty());
    }

    #[test]
    fn cap_and_pathological_inputs_are_bounded() {
        // Candidate cap.
        let mut text = String::new();
        for i in 0..500 {
            text.push_str(&format!("password{i}: Value{i:05}x "));
        }
        let ex = extract_union(&text, Budget::default());
        assert!(ex.candidates.len() <= MAX_CANDIDATES);
        // Scan cap: secret past 32768 chars is not scanned.
        let mut big = "a ".repeat(20_000);
        big.push_str("password is LatePass12345");
        let ex = extract_union(&big, Budget::default());
        assert!(!ex.candidates.iter().any(|c| c.value == "LatePass12345"));
        // Pathological: one huge token, label spam, quote spam.
        for text in [
            "x".repeat(200_000),
            "password ".repeat(10_000),
            "\"".repeat(50_000),
            "a=".repeat(30_000),
            "🔐".repeat(40_000),
        ] {
            let ex = extract_union(&text, Budget::default());
            assert!(ex.candidates.len() <= MAX_CANDIDATES);
        }
        // Occurrence cap: value repeated everywhere.
        let text = "aaaa ".repeat(6_000);
        let rec = spans::span_record("aaaa", &text, None);
        assert!(rec.occurrences.len() <= spans::MAX_OCCURRENCES);
        assert!(rec.truncated);
    }

    #[test]
    fn deadline_fail_open_partial() {
        let text = "password is Alpha12345 ".repeat(2_000);
        let budget = Budget {
            deadline: Some(Instant::now() - std::time::Duration::from_millis(1)),
            ..Budget::default()
        };
        let ex = extract_union(&text, budget);
        assert!(ex.incomplete, "expired deadline must mark incomplete");
        assert!(ex.candidates.len() <= MAX_CANDIDATES);
    }

    #[test]
    fn dummy_when_nothing_found() {
        let ex = extract_union("hello world this is plain prose", Budget::default());
        assert!(ex.dummy);
        assert_eq!(ex.candidates.len(), 1);
        assert_eq!(ex.candidates[0].source, "dummy");
    }

    #[test]
    fn suppress_label_names_and_codewords() {
        // v3 suppresses the label-name value; union then falls
        // back to the dummy candidate (same as Python build_union).
        let ex = extract_v3(
            "api_key = api_key_value_name and token: true",
            Budget::default(),
        );
        assert!(!ex
            .candidates
            .iter()
            .any(|c| c.value == "api_key_value_name"));
        let ex = extract_union(
            "api_key = api_key_value_name and token: true",
            Budget::default(),
        );
        assert!(ex.dummy);
    }

    // ---- Eli BLOCK #345 regressions ----

    #[test]
    fn b1_exponential_decode_span_terminates() {
        // decode_once used to recurse down BOTH the label= and
        // prefix: branches with no budget: this span hung past a
        // 50ms deadline indefinitely.
        let text = "YWE9YmI6".repeat(30) + "JQ==";
        let start = Instant::now();
        let ex = extract_union(
            &text,
            Budget {
                deadline: Some(Instant::now() + std::time::Duration::from_millis(50)),
                ..Budget::default()
            },
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "decode span must terminate, took {:?}",
            start.elapsed()
        );
        assert!(ex.candidates.len() <= MAX_CANDIDATES);
        // And without a deadline it still completes (memoised).
        let ex = extract_union(&text, Budget::default());
        assert!(ex.candidates.len() <= MAX_CANDIDATES);
    }

    #[test]
    fn b2_byte_cap_mid_char_does_not_panic() {
        // Base extractor's 32KiB byte cap used to cut the 2-byte
        // 'é' in half; slicing the variant at that offset panicked.
        let text = "a".repeat(32_767) + "é";
        let ex = extract_union(&text, Budget::default());
        assert!(ex.candidates.len() <= MAX_CANDIDATES);
        let ex = extract_v3(&text, Budget::default());
        assert!(ex.candidates.len() <= MAX_CANDIDATES);
        // Same shape with a label so the long token is a value.
        let text = format!("password: {}é tail", "a".repeat(32_750));
        let ex = extract_union(&text, Budget::default());
        assert!(ex.candidates.len() <= MAX_CANDIDATES);
        // Multi-byte chars straddling the cap at other widths.
        for ch in ["é", "€", "🔐"] {
            let text = "a".repeat(32_766) + ch + &"b".repeat(100);
            let _ = extract_union(&text, Budget::default());
        }
    }

    #[test]
    fn dummy_span_is_unlocated_abstain() {
        let ex = extract_union("hello world this is plain prose", Budget::default());
        assert!(ex.dummy);
        let c = &ex.candidates[0];
        assert_eq!(c.span.kind, SpanKind::Unlocated);
        assert_eq!(c.span.kind.trust(), SpanTrust::Abstain);
        assert!(c.span.occurrences.is_empty());
    }

    #[test]
    fn debug_output_is_redacted() {
        let ex = extract_union("password is Alpha12345 ok", Budget::default());
        let dbg = format!("{ex:?}");
        assert!(
            !dbg.contains("Alpha12345"),
            "extraction debug leaked: {dbg}"
        );
        let c = find(&ex, "Alpha12345").expect("candidate");
        let dbg = format!("{c:?}");
        assert!(!dbg.contains("Alpha12345"), "candidate debug leaked: {dbg}");
        assert!(dbg.contains("value_len"), "candidate debug: {dbg}");
        assert!(!c.span.occurrences.is_empty());
        let dbg = format!("{:?}", c.span.occurrences[0]);
        assert!(
            !dbg.contains("Alpha12345"),
            "occurrence debug leaked: {dbg}"
        );
        assert!(dbg.contains("value_len"), "occurrence debug: {dbg}");
        // Context windows must not leak either.
        assert!(!format!("{c:?}").contains("password is"));
    }

    #[test]
    fn budget_is_clamped_to_hard_caps() {
        // max_chars above the ceiling does not widen the scan.
        let mut big = "a ".repeat(20_000);
        big.push_str("password is LatePass12345");
        let ex = extract_union(
            &big,
            Budget {
                max_chars: usize::MAX,
                max_candidates: usize::MAX,
                deadline: None,
            },
        );
        assert!(!ex.candidates.iter().any(|c| c.value == "LatePass12345"));
        assert!(ex.candidates.len() <= MAX_CANDIDATES);
        assert!(ex.incomplete, "cut scan window must mark incomplete");
        // max_candidates above the ceiling does not widen the cap.
        let mut text = String::new();
        for i in 0..500 {
            text.push_str(&format!("password{i}: Value{i:05}x "));
        }
        let ex = extract_union(
            &text,
            Budget {
                max_candidates: usize::MAX,
                ..Budget::default()
            },
        );
        assert!(ex.candidates.len() <= MAX_CANDIDATES);
    }

    #[test]
    fn zero_candidate_budget_yields_nothing_not_dummy() {
        for text in ["hello world plain prose", "password is Alpha12345"] {
            let budget = Budget {
                max_candidates: 0,
                ..Budget::default()
            };
            let ex = extract_union(text, budget);
            assert!(ex.candidates.is_empty(), "union zero budget: {text:?}");
            assert!(!ex.dummy);
            assert!(ex.incomplete);
            let ex = extract_v3(text, budget);
            assert!(ex.candidates.is_empty(), "v3 zero budget: {text:?}");
            assert!(!ex.dummy);
            assert!(ex.incomplete);
        }
    }

    #[test]
    fn contexts_clamp_mid_char_and_out_of_range_offsets() {
        let text = "café password is Alpha12345 ok";
        let e_start = text.find('é').unwrap();
        let rec = SpanRecord {
            kind: SpanKind::Exact,
            occurrences: vec![
                // start/end inside the 2-byte 'é'
                Occurrence {
                    start: e_start + 1,
                    end: e_start + 1,
                    value: "x".to_string(),
                },
                // past the end of the string
                Occurrence {
                    start: text.len() + 100,
                    end: text.len() + 200,
                    value: "y".to_string(),
                },
            ],
            glue: false,
            truncated: false,
        };
        let ctx = spans::contexts(&rec, text, 160, 80);
        assert_eq!(ctx.len(), 2);
        assert!(ctx[0].0.ends_with("caf"), "before clamped: {:?}", ctx[0].0);
        assert!(
            ctx[0].2.starts_with(" password"),
            "after clamped: {:?}",
            ctx[0].2
        );
        assert_eq!(ctx[1].0, text);
        assert_eq!(ctx[1].2, "");
    }

    #[test]
    fn expired_deadline_span_record_is_truncated_unlocated() {
        let past = Some(Instant::now() - std::time::Duration::from_millis(1));
        // Recovered path (candidate not verbatim in text).
        let rec = spans::span_record("password Hunter2x", "password: Hunter2x ok", past);
        assert_eq!(rec.kind, SpanKind::Unlocated);
        assert!(rec.truncated, "recovered deadline must mark truncated");
        // Exact path with an expired deadline.
        let rec = spans::span_record("Alpha12345", "password is Alpha12345", past);
        assert!(rec.truncated, "exact deadline must mark truncated");
    }

    #[test]
    fn protected_partial_overlap_keeps_remainder() {
        // Merged lookup intervals: nested/overlapping protected
        // spans collapse to disjoint sorted intervals.
        let merged = merge_protected(&[(0, 100), (10, 20), (90, 120), (200, 210), (210, 220)]);
        assert_eq!(merged, vec![(0, 120), (200, 220)]);
        // No overlap: whole range survives.
        assert_eq!(subtract_protected(&merged, 130, 150), vec![(130, 150)]);
        // Fully protected: nothing survives.
        assert!(subtract_protected(&merged, 10, 20).is_empty());
        assert!(subtract_protected(&merged, 0, 120).is_empty());
        // Protected island: both remainders survive instead of
        // the range being dropped whole (which leaked them).
        assert_eq!(
            subtract_protected(&[(10, 12)], 0, 20),
            vec![(0, 10), (12, 20)]
        );
        // Partial overlaps at either edge.
        assert_eq!(subtract_protected(&[(0, 5)], 0, 20), vec![(5, 20)]);
        assert_eq!(subtract_protected(&[(15, 30)], 0, 20), vec![(0, 15)]);
        // Multiple islands.
        assert_eq!(
            subtract_protected(&[(3, 5), (10, 12), (18, 25)], 0, 20),
            vec![(0, 3), (5, 10), (12, 18)]
        );
        // Adjacent protected spans do not eat the range.
        assert_eq!(subtract_protected(&[(0, 10)], 10, 20), vec![(10, 20)]);
        assert_eq!(subtract_protected(&[(20, 30)], 0, 20), vec![(0, 20)]);
        // Empty range / no protected.
        assert!(subtract_protected(&merged, 5, 5).is_empty());
        assert_eq!(subtract_protected(&[], 5, 9), vec![(5, 9)]);
    }

    #[test]
    fn accepted_span_cap_and_decide_deadline_break() {
        // Accepted-span cap: the same accepted secret repeated
        // past the cap yields at most MAX_ACCEPTED_SPANS spans
        // and reports incomplete instead of cloning unbounded.
        let text =
            "the wifi password is Tr0picThunder9 ".to_string() + &"Tr0picThunder9 ".repeat(3_000);
        let start = Instant::now();
        let out = detect_spans(&text, Budget::default());
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
        assert!(
            out.accepted.len() <= MAX_ACCEPTED_SPANS,
            "accepted {} over cap",
            out.accepted.len()
        );
        assert!(
            out.accepted.len() >= 2_000,
            "cap fixture should saturate: {}",
            out.accepted.len()
        );
        assert!(out.incomplete, "cap hit must report: {out:?}");
        // Decide loop breaks on an expired deadline: no
        // decisions are produced past it, outcome incomplete.
        let budget = Budget {
            deadline: Some(Instant::now() - std::time::Duration::from_millis(1)),
            ..Budget::default()
        };
        let out = detect_spans(&"password is Alpha12345x ".repeat(500), budget);
        assert!(out.incomplete, "{out:?}");
        assert!(out.decisions.is_empty(), "decide past deadline: {out:?}");
        assert!(out.accepted.is_empty(), "{out:?}");
    }

    /// Parity dump harness (not a gate): reads JSONL texts from
    /// SD_PARITY_IN, writes candidate JSONL to SD_PARITY_OUT.
    /// Run manually against panel/frozen/chaos; never in CI.
    #[test]
    #[ignore]
    fn parity_dump() {
        let input = std::env::var("SD_PARITY_IN").expect("SD_PARITY_IN");
        let output = std::env::var("SD_PARITY_OUT").expect("SD_PARITY_OUT");
        let data = std::fs::read_to_string(&input).expect("read input");
        let mut out = String::new();
        for line in data.lines() {
            let row: serde_json::Value = serde_json::from_str(line).expect("jsonl");
            let text = row["text"].as_str().unwrap_or("");
            let ex = extract_union(text, Budget::default());
            let cands: Vec<serde_json::Value> = ex
                .candidates
                .iter()
                .map(|c| {
                    serde_json::json!([
                        c.value,
                        c.before,
                        c.after,
                        c.prio,
                        c.source,
                        format!("{:?}", c.span.kind),
                        c.span
                            .occurrences
                            .iter()
                            .map(|o| serde_json::json!([o.start, o.end, o.value]))
                            .collect::<Vec<_>>(),
                    ])
                })
                .collect();
            out.push_str(&serde_json::json!({"cands": cands, "dummy": ex.dummy}).to_string());
            out.push('\n');
        }
        std::fs::write(&output, out).expect("write output");
    }
    #[test]
    fn detect_spans_synthetic_golden() {
        // (text, secret that must be masked, substring at span)
        for (text, secret) in [
            ("the wifi password is Tr0picThunder9 ok", "Tr0picThunder9"),
            (
                concat!("api_key = \"sk_live_", "9fK2mQ7xR4tW8zB3nV6p\""),
                concat!("sk_live_", "9fK2mQ7xR4tW8zB3nV6p"),
            ),
            ("use \"BlueMango77x\" as the password", "BlueMango77x"),
            ("IDENTIFIED BY 'SqlPassw0rd9x'", "SqlPassw0rd9x"),
        ] {
            let out = detect_spans(text, Budget::default());
            assert!(
                out.accepted
                    .iter()
                    .any(|a| a.secret == secret && &text[a.start..a.end] == secret),
                "{text:?} should mask {secret:?}: {out:?}"
            );
        }
        // Protected placeholder never masked, span reported.
        let text = "api_key = your_api_key_here and password is RealPass123x";
        let out = detect_spans(text, Budget::default());
        assert!(
            !out.accepted.iter().any(|a| a.secret.contains("your_api")),
            "{out:?}"
        );
        assert!(
            out.protected
                .iter()
                .any(|&(s, e)| &text[s..e] == "your_api_key_here"),
            "protected span: {out:?}"
        );
        // Negated-only value not masked.
        let out = detect_spans("the password is not OldPass123x anymore", Budget::default());
        assert!(
            !out.accepted.iter().any(|a| a.secret == "OldPass123x"),
            "{out:?}"
        );
        // Plain prose: dummy candidate (Unlocated/abstain) is
        // never scored or decided — no spans, no decisions.
        let out = detect_spans("hello world this is plain prose", Budget::default());
        assert!(out.accepted.is_empty(), "{out:?}");
        assert!(out.protected.is_empty(), "{out:?}");
        assert!(out.decisions.is_empty(), "{out:?}");
        assert!(!out.incomplete, "{out:?}");
        // Over-ceiling budget is clamped in detect_spans too, and
        // a zero candidate budget yields an incomplete empty
        // outcome (not the dummy, never a reject).
        let out = detect_spans(
            &"a ".repeat(20_000),
            Budget {
                max_chars: usize::MAX,
                max_candidates: usize::MAX,
                deadline: None,
            },
        );
        assert!(out.incomplete, "clamped scan window: {out:?}");
        let out = detect_spans(
            "password is Alpha12345x",
            Budget {
                max_candidates: 0,
                ..Budget::default()
            },
        );
        assert!(
            out.accepted.is_empty() && out.decisions.is_empty(),
            "{out:?}"
        );
        assert!(out.incomplete, "{out:?}");
        // Deadline fail-open: partial/empty, incomplete, no panic.
        let budget = Budget {
            deadline: Some(Instant::now() - std::time::Duration::from_millis(1)),
            ..Budget::default()
        };
        let out = detect_spans(&"password is Alpha12345x ".repeat(500), budget);
        assert!(out.incomplete);
    }

    /// Decide7 parity dump (not a gate): reads JSONL rows
    /// {text, cands:[[value,before,after,prio,source]..], scores:[..]}
    /// from SD_PARITY_IN, writes per-candidate decisions to
    /// SD_PARITY_OUT. Scores are supplied (Python pair average) so
    /// this isolates arms parity from int8 score flips.
    #[test]
    #[ignore]
    fn parity_dump_decide7() {
        let input = std::env::var("SD_PARITY_IN").expect("SD_PARITY_IN");
        let output = std::env::var("SD_PARITY_OUT").expect("SD_PARITY_OUT");
        let data = std::fs::read_to_string(&input).expect("read input");
        let mut out = String::new();
        for line in data.lines() {
            let row: serde_json::Value = serde_json::from_str(line).expect("jsonl");
            let text = row["text"].as_str().unwrap_or("");
            let bounded: String = text.chars().take(MAX_SCAN_CHARS).collect();
            let mut decisions = Vec::new();
            let cands = row["cands"].as_array().cloned().unwrap_or_default();
            let scores = row["scores"].as_array().cloned().unwrap_or_default();
            for (i, c) in cands.iter().enumerate() {
                let value = c[0].as_str().unwrap_or("").to_string();
                // Dummy rows keep extraction semantics: span forced
                // Unlocated/abstain, never exact support (span
                // parity differs on dummy rows by design).
                let span = if c[4].as_str() == Some("dummy") {
                    SpanRecord {
                        kind: SpanKind::Unlocated,
                        occurrences: Vec::new(),
                        glue: false,
                        truncated: false,
                    }
                } else {
                    spans::span_record(&value, &bounded, None)
                };
                let cand = Candidate {
                    span,
                    value,
                    before: c[1].as_str().unwrap_or("").to_string(),
                    after: c[2].as_str().unwrap_or("").to_string(),
                    prio: c[3].as_i64().unwrap_or(0),
                    source: match c[4].as_str().unwrap_or("") {
                        "vf5" => "vf5",
                        "prose2" => "prose2",
                        "sql" => "sql",
                        "dummy" => "dummy",
                        _ => "other",
                    },
                };
                let nn = scores.get(i).and_then(|s| s.as_f64()).map(|s| s as f32);
                let d = arms::decide7_at(&cand, nn, &bounded);
                decisions.push(serde_json::json!({
                    "accepted": d.accepted,
                    "by": d.accepted_by,
                    "protect": d.hard_protect,
                    "veto": d.shell.veto_reason,
                    "support": d.shell.support,
                    "f2_outcome": d.f2_outcome.map(|o| format!("{o:?}")),
                    "outcome": format!("{:?}", d.outcome(nn)),
                }));
            }
            out.push_str(&serde_json::json!({"decisions": decisions}).to_string());
            out.push('\n');
        }
        std::fs::write(&output, out).expect("write output");
    }
    /// Perf harness (not a gate): SD_PERF=1 cargo test -- --ignored
    /// perf_detect_spans --nocapture. Prints p50/p99/max ms.
    #[test]
    #[ignore]
    fn perf_detect_spans() {
        let cases: Vec<(&str, String)> = vec![
            (
                "prose-2k",
                "the quick brown fox jumps over the lazy dog. ".repeat(45),
            ),
            (
                "secret-mix",
                concat!(
                    "api_key = \"sk_live_",
                    "9fK2mQ7xR4tW8zB3nV6p\" and the wifi password is Tr0picThunder9 ok "
                )
                .repeat(20),
            ),
            (
                "label-heavy",
                "password: Value12345x token: Abcdef12345 secret: Xyz98765abc ".repeat(200),
            ),
            ("scan-cap-32k", "a ".repeat(16_384)),
            ("huge-token", "x".repeat(200_000)),
            ("quote-spam", "\"".repeat(50_000)),
        ];
        for (name, text) in &cases {
            let _ = detect_spans(text, Budget::default());
            let mut ts: Vec<f64> = Vec::new();
            for _ in 0..20 {
                let t0 = Instant::now();
                let out = detect_spans(text, Budget::default());
                std::hint::black_box(&out);
                ts.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            ts.sort_by(|a, b| a.partial_cmp(b).unwrap());
            eprintln!(
                "perf {name}: p50={:.3}ms p99={:.3}ms max={:.3}ms",
                ts[ts.len() / 2],
                ts[(ts.len() as f64 * 0.99) as usize - 1],
                ts[ts.len() - 1]
            );
        }
        // Phase breakdown on secret-mix (debug build; relative only).
        let text = &cases[1].1;
        let t0 = Instant::now();
        let ex = extract_union(text, Budget::default());
        eprintln!(
            "phase extract: {:.3}ms cands={}",
            t0.elapsed().as_secs_f64() * 1000.0,
            ex.candidates.len()
        );
        let cands: Vec<(&str, &str, &str)> = ex
            .candidates
            .iter()
            .map(|c| (c.value.as_str(), c.before.as_str(), c.after.as_str()))
            .collect();
        let t0 = Instant::now();
        let scores = model::pair_prob_batch(&cands, None);
        eprintln!("phase score: {:.3}ms", t0.elapsed().as_secs_f64() * 1000.0);
        let t0 = Instant::now();
        let mut acc = Vec::new();
        for (c, nn) in ex.candidates.iter().zip(scores.iter()) {
            let d = arms::decide7_at(c, *nn, text);
            if d.accepted {
                acc.push(c.value.clone());
            }
        }
        eprintln!(
            "phase decide: {:.3}ms accepted={}",
            t0.elapsed().as_secs_f64() * 1000.0,
            acc.len()
        );
        let t0 = Instant::now();
        let mut loc = locator::Locator::new(text);
        for v in &acc {
            std::hint::black_box(loc.locate(v, None));
        }
        eprintln!("phase locate: {:.3}ms", t0.elapsed().as_secs_f64() * 1000.0);
    }
}
