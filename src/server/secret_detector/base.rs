//! Bounded candidate extraction: faithful byte-level port of round2
//! predict.py extract_candidates (order matters: PEM, basic-auth URL, -u,
//! known-format spans, label-triggered values, generic assignments, long
//! tokens). Caps: 32 KiB scan, 64 candidates, 512 keyword hits, 160 label
//! attempts, 128 B label-to-value gap (Python unbounded; bounded-work
//! deviation, long-token shell still proposes the value).

// Byte helpers inlined from goblin-rust util.rs (ASCII semantics).
fn eq_ci(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.eq_ignore_ascii_case(y))
}
fn starts_ci(hay: &[u8], needle: &[u8]) -> bool {
    hay.len() >= needle.len() && eq_ci(&hay[..needle.len()], needle)
}
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && hay.len() >= needle.len()
        && hay.windows(needle.len()).any(|w| w == needle)
}
fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c | 0x1c..=0x1f)
}
use std::time::Instant;

pub(super) const MAX_SCAN_BYTES: usize = 32_768;
pub(super) const MAX_CANDIDATES: usize = 64;
pub(super) const MAX_KEYWORD_HITS: usize = 512;
pub(super) const MAX_LABEL_ATTEMPTS: usize = 160;
pub(super) const MAX_SCORED_CAND_BYTES: usize = 512;
pub(super) const CONTEXT_BEFORE: usize = 64;
pub(super) const CONTEXT_AFTER: usize = 40;
pub(super) const MAX_LABEL_GAP: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Candidate {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) before_start: usize,
    pub(super) before_end: usize,
    pub(super) after_start: usize,
    pub(super) after_end: usize,
    pub(super) priority: u8, // 0 = label/known, 1 = generic/long
}

const KWS: [&[u8]; 36] = [
    b"password",
    b"passwd",
    b"passphrase",
    b"secret",
    b"token",
    b"api",
    b"auth",
    b"bearer",
    b"basic",
    b"credential",
    b"private",
    b"public",
    b"publishable",
    b"client",
    b"hash",
    b"sha256",
    b"sha1",
    b"sha512",
    b"checksum",
    b"etag",
    b"fingerprint",
    b"digest",
    b"uuid",
    b"session",
    b"commit",
    b"pwd",
    b"signing",
    b"encryption",
    b"master",
    b"access",
    b"refresh",
    b"consumer",
    b"pin",
    b"wifi",
    b"webhook",
    b"vault",
    // note: b"key" is 37th in Python; handled via KWS_EXTRA below to keep
    // the array size honest in one place.
];
const KW_KEY: &[u8] = b"key";

fn all_kws() -> impl Iterator<Item = &'static [u8]> {
    KWS.iter().copied().chain(std::iter::once(KW_KEY))
}

const STOP: [&[u8]; 24] = [
    b"the",
    b"this",
    b"that",
    b"must",
    b"should",
    b"expired",
    b"reset",
    b"field",
    b"count",
    b"length",
    b"policy",
    b"manager",
    b"hash",
    b"value",
    b"bearer",
    b"basic",
    b"entication",
    b"orization",
    b"required",
    b"missing",
    b"invalid",
    b"unset",
    b"rotated",
    b"stored",
];
const STOP2: [&[u8]; 2] = [b"configured", b"documentation"];
// Python _STOP also has "example" (27 entries total with the two above sets
// counting 24+2+1). Checked separately to keep arrays exact.
const STOP_EXAMPLE: &[u8] = b"example";

const KNOWN_SPAN_PREFIXES: [&[u8]; 37] = [
    b"sk-ant-",
    b"sk-or-v1-",
    b"sk-proj-",
    b"sk_live_",
    b"sk_test_",
    b"rk_live_",
    b"rk_test_",
    b"whsec_",
    b"gsk_",
    b"ghp_",
    b"gho_",
    b"ghu_",
    b"ghs_",
    b"ghr_",
    b"github_pat_",
    b"glpat-",
    b"xoxb-",
    b"xoxp-",
    b"xoxa-",
    b"xoxs-",
    b"AKIA",
    b"ASIA",
    b"AIza",
    b"hf_",
    b"r8_",
    b"pplx-",
    b"xai-",
    b"SG.",
    b"dop_v1_",
    b"npm_",
    b"pypi-",
    b"sq0atp-",
    b"sq0csp-",
    b"shpat_",
    b"lin_api_",
    b"sbp_",
    b"nvapi-",
];
// Python regex xox[bpas]- covers the four xox prefixes above. nvapi- is not
// in the Python span regex (it arrives via label/long-token paths); it is
// listed here only if present in Python -- it is NOT, so drop it at runtime
// by capping the slice used below.
const KNOWN_SPAN_USED: usize = 36;

fn expired(deadline: Option<Instant>) -> bool {
    deadline.map_or(false, |d| Instant::now() >= d)
}

struct Collector<'a> {
    text: &'a [u8],
    out: Vec<Candidate>,
    spans: Vec<(usize, usize)>,
    seen: Vec<(usize, usize)>,
}

impl<'a> Collector<'a> {
    /// Python add(): rstrip .,;: ; len>=4; dedupe (start,value); no overlap.
    /// Returns true when the 64-candidate cap is reached.
    fn add(&mut self, mut start: usize, mut end: usize, prio: u8) -> bool {
        while end > start && matches!(self.text[end - 1], b'.' | b',' | b';' | b':') {
            end -= 1;
        }
        if end - start < 4 {
            return false;
        }
        if self.seen.contains(&(start, end)) {
            return false;
        }
        if self.spans.iter().any(|&(a, e)| start < e && a < end) {
            return false;
        }
        self.seen.push((start, end));
        self.spans.push((start, end));
        let scan_len = self.text.len();
        self.out.push(Candidate {
            start,
            end,
            before_start: start.saturating_sub(CONTEXT_BEFORE),
            before_end: start,
            after_start: end,
            after_end: (end + CONTEXT_AFTER).min(scan_len),
            priority: prio,
        });
        let _ = &mut start;
        self.out.len() >= MAX_CANDIDATES
    }
}

fn find_sub(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from >= hay.len() || needle.len() > hay.len() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

/// Emulates Python _AFTER regex at pos (just past a keyword):
/// (?:ization|entication|s)?(?:[ _\-]?(?:key|secret|id|token|keys|code))?
/// ["']?\s*(is|to|:|=|=>|>)?\s*["'`]?\s*(value)
/// value = [A-Za-z0-9$<{\*!@#%^&][A-Za-z0-9_\-\.+/~=!$#%@*^&]{3,}
/// Regex priority/backtracking order preserved. Returns (sep, vstart, vend).
fn match_after(text: &[u8], p0: usize) -> Option<(bool, usize, usize)> {
    let limit = (p0 + MAX_LABEL_GAP).min(text.len());
    let mut group1: Vec<usize> = Vec::with_capacity(4);
    for alt in [&b"ization"[..], b"entication", b"s"] {
        if p0 <= text.len() && starts_ci(&text[p0.min(text.len())..], alt) {
            group1.push(p0 + alt.len());
        }
    }
    group1.push(p0);

    for p1 in group1 {
        if p1 > limit {
            continue;
        }
        let mut suffix: Vec<usize> = Vec::with_capacity(10);
        let push = |v: usize, suffix: &mut Vec<usize>| {
            if v <= limit && !suffix.contains(&v) {
                suffix.push(v);
            }
        };
        if p1 < text.len() && matches!(text[p1], b' ' | b'_' | b'-') {
            for alt in [&b"key"[..], b"secret", b"id", b"token", b"keys", b"code"] {
                if starts_ci(&text[p1 + 1..], alt) {
                    push(p1 + 1 + alt.len(), &mut suffix);
                }
            }
        }
        for alt in [&b"key"[..], b"secret", b"id", b"token", b"keys", b"code"] {
            if p1 <= text.len() && starts_ci(&text[p1.min(text.len())..], alt) {
                push(p1 + alt.len(), &mut suffix);
            }
        }
        push(p1, &mut suffix);

        for p2 in suffix {
            let mut quotes: Vec<usize> = Vec::with_capacity(2);
            if p2 < text.len() && matches!(text[p2], b'"' | b'\'') {
                quotes.push(p2 + 1);
            }
            quotes.push(p2);
            for p3 in quotes {
                let mut p4 = p3;
                while p4 < limit && is_space(text[p4]) {
                    p4 += 1;
                }
                if p4 >= text.len() {
                    continue;
                }
                // separator options in regex order: is | to | : | = | => | >
                let mut seps: Vec<(bool, usize)> = Vec::with_capacity(7);
                if starts_ci(&text[p4..], b"is") {
                    seps.push((true, p4 + 2));
                }
                if starts_ci(&text[p4..], b"to") {
                    seps.push((true, p4 + 2));
                }
                if text[p4] == b':' {
                    seps.push((true, p4 + 1));
                }
                if text[p4] == b'=' {
                    seps.push((true, p4 + 1));
                }
                if starts_ci(&text[p4..], b"=>") {
                    seps.push((true, p4 + 2));
                }
                if text[p4] == b'>' {
                    seps.push((true, p4 + 1));
                }
                seps.push((false, p4));

                for (sep, p5) in seps {
                    if p5 > limit {
                        continue;
                    }
                    let mut p6 = p5;
                    while p6 < limit && is_space(text[p6]) {
                        p6 += 1;
                    }
                    let mut quotes2: Vec<usize> = Vec::with_capacity(2);
                    if p6 < text.len() && matches!(text[p6], b'"' | b'\'' | b'`') {
                        quotes2.push(p6 + 1);
                    }
                    quotes2.push(p6);
                    for p7 in quotes2 {
                        let mut p8 = p7;
                        while p8 < limit && is_space(text[p8]) {
                            p8 += 1;
                        }
                        if p8 > limit || p8 >= text.len() {
                            continue;
                        }
                        let c0 = text[p8];
                        if !(c0.is_ascii_alphanumeric()
                            || matches!(
                                c0,
                                b'$' | b'<' | b'{' | b'*' | b'!' | b'@' | b'#' | b'%' | b'^' | b'&'
                            ))
                        {
                            continue;
                        }
                        let mut vend = p8 + 1;
                        while vend < text.len()
                            && (text[vend].is_ascii_alphanumeric()
                                || matches!(
                                    text[vend],
                                    b'_' | b'-'
                                        | b'.'
                                        | b'+'
                                        | b'/'
                                        | b'~'
                                        | b'='
                                        | b'!'
                                        | b'$'
                                        | b'#'
                                        | b'%'
                                        | b'@'
                                        | b'*'
                                        | b'^'
                                        | b'&'
                                ))
                        {
                            vend += 1;
                        }
                        if vend - p8 >= 4 {
                            return Some((sep, p8, vend));
                        }
                    }
                }
            }
        }
    }
    None
}

pub(super) fn extract(text: &[u8], deadline: Option<Instant>) -> (Vec<Candidate>, bool) {
    let mut scan_len = text.len().min(MAX_SCAN_BYTES);
    while scan_len > 0 && scan_len < text.len() && (text[scan_len] & 0xC0) == 0x80 {
        scan_len -= 1;
    }
    let text = &text[..scan_len];
    let mut col = Collector {
        text,
        out: Vec::new(),
        spans: Vec::new(),
        seen: Vec::new(),
    };

    // 1. PEM header
    if contains(text, b"PRIVATE KEY") && contains(text, b"BEGIN") {
        if let Some(i) = find_sub(text, b"-----BEGIN", 0) {
            if let Some(j) = find_sub(text, b"PRIVATE KEY-----", i) {
                if j > i && col.add(i, j + 16, 0) {
                    return (col.out, false);
                }
            }
        }
    }
    // 2. URL basic-auth password: ://[^/\s:@]+:([^\s@/]{4,})@
    {
        let mut from = 0;
        while let Some(i) = find_sub(text, b"://", from) {
            let user_start = i + 3;
            let mut p = user_start;
            while p < scan_len && !matches!(text[p], b'/' | b':' | b'@') && !is_space(text[p]) {
                p += 1;
            }
            if p > user_start && p < scan_len && text[p] == b':' {
                let vstart = p + 1;
                let mut vend = vstart;
                while vend < scan_len
                    && text[vend] != b'@'
                    && text[vend] != b'/'
                    && !is_space(text[vend])
                {
                    vend += 1;
                }
                if vend < scan_len && text[vend] == b'@' && vend - vstart >= 4 {
                    if col.add(vstart, vend, 0) {
                        return (col.out, false);
                    }
                    from = vend + 1;
                    continue;
                }
            }
            from = i + 3;
            if expired(deadline) {
                return (col.out, true);
            }
        }
    }
    // 3. curl -u user:pass
    {
        let mut from = 0;
        while let Some(i) = find_sub(text, b"-u", from) {
            let mut p = i + 2;
            if p < scan_len && is_space(text[p]) {
                while p < scan_len && is_space(text[p]) {
                    p += 1;
                }
                let user_start = p;
                while p < scan_len && text[p] != b':' && !is_space(text[p]) {
                    p += 1;
                }
                if p > user_start && p < scan_len && text[p] == b':' {
                    let vstart = p + 1;
                    let mut vend = vstart;
                    while vend < scan_len && !is_space(text[vend]) {
                        vend += 1;
                    }
                    if vend - vstart >= 4 && col.add(vstart, vend, 0) {
                        return (col.out, false);
                    }
                }
            }
            from = i + 2;
            if expired(deadline) {
                return (col.out, true);
            }
        }
    }
    // 4. Known-format spans + JWT (leftmost, alternation order)
    {
        let mut i = 0;
        let mut steps = 0usize;
        while i < scan_len {
            steps += 1;
            if steps % 4096 == 1 && expired(deadline) {
                return (col.out, true);
            }
            let mut matched: Option<usize> = None;
            // first-byte dispatch into KNOWN_SPAN_PREFIXES indices
            let prefix_idx: &[usize] = match text[i] {
                b's' => &[0, 1, 2, 3, 4, 31, 32, 33, 35],
                b'S' => &[27],
                b'r' => &[5, 6, 24],
                b'w' => &[7],
                b'g' => &[8, 9, 10, 11, 12, 13, 14, 15],
                b'x' => &[16, 17, 18, 19, 26],
                b'A' => &[20, 21, 22],
                b'h' => &[23],
                b'p' => &[25, 30],
                b'd' => &[28],
                b'n' => &[29],
                b'l' => &[34],
                _ => &[],
            };
            for &pi in prefix_idx {
                if pi >= KNOWN_SPAN_USED {
                    continue;
                }
                let prefix = KNOWN_SPAN_PREFIXES[pi];
                // Python span regex is case-sensitive: exact match only.
                if text[i..].starts_with(prefix) {
                    let vstart = i + prefix.len();
                    let mut vend = vstart;
                    while vend < scan_len
                        && vend - vstart < 200
                        && (text[vend].is_ascii_alphanumeric()
                            || matches!(text[vend], b'_' | b'-' | b'.'))
                    {
                        vend += 1;
                    }
                    if vend - vstart >= 8 {
                        matched = Some(vend);
                        break;
                    }
                }
            }
            if matched.is_none() && text[i..].starts_with(b"eyJ") {
                // eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,}\.[A-Za-z0-9_-]{4,}
                let seg = |mut p: usize| -> usize {
                    while p < scan_len
                        && (text[p].is_ascii_alphanumeric() || matches!(text[p], b'_' | b'-'))
                    {
                        p += 1;
                    }
                    p
                };
                let a = seg(i + 3);
                if a - (i + 3) >= 8 && a < scan_len && text[a] == b'.' {
                    let b = seg(a + 1);
                    if b - (a + 1) >= 4 && b < scan_len && text[b] == b'.' {
                        let c = seg(b + 1);
                        if c - (b + 1) >= 4 {
                            matched = Some(c);
                        }
                    }
                }
            }
            if let Some(vend) = matched {
                if col.add(i, vend, 0) {
                    return (col.out, false);
                }
                i = vend;
            } else {
                i += 1;
            }
        }
    }
    // 5. Label-triggered values via keyword hits.
    // Python: hits collected per keyword in _KWS order under global 512 cap,
    // then sorted by (pos, kw), first 160 attempted. Single pass here with
    // first-byte dispatch, assembled in Python's keyword order.
    {
        let kws: Vec<&[u8]> = all_kws().collect();
        let mut per_kw: Vec<Vec<usize>> = vec![Vec::new(); kws.len()];
        let mut i = 0;
        let mut steps = 0usize;
        while i < scan_len {
            steps += 1;
            if steps % 4096 == 1 && expired(deadline) {
                return (col.out, true);
            }
            // first-byte dispatch into all_kws() indices (order = Python _KWS)
            let cand_idx: &[usize] = match text[i].to_ascii_lowercase() {
                b'p' => &[0, 1, 2, 10, 11, 12, 25, 32],
                b's' => &[3, 15, 16, 17, 23, 26],
                b't' => &[4],
                b'a' => &[5, 6, 29],
                b'b' => &[7, 8],
                b'c' => &[9, 13, 18, 24, 31],
                b'h' => &[14],
                b'e' => &[19, 27],
                b'f' => &[20],
                b'd' => &[21],
                b'u' => &[22],
                b'm' => &[28],
                b'r' => &[30],
                b'w' => &[33, 34],
                b'v' => &[35],
                b'k' => &[36],
                _ => &[],
            };
            for &ki in cand_idx {
                let kw = kws[ki];
                if per_kw[ki].len() < MAX_KEYWORD_HITS
                    && i + kw.len() <= scan_len
                    && eq_ci(&text[i..i + kw.len()], kw)
                {
                    per_kw[ki].push(i);
                }
            }
            i += 1;
        }
        let mut hits: Vec<(usize, usize)> = Vec::new();
        'assemble: for (ki, positions) in per_kw.iter().enumerate() {
            for &pos in positions {
                if hits.len() >= MAX_KEYWORD_HITS {
                    break 'assemble;
                }
                hits.push((pos, ki));
            }
        }
        hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| kws[a.1].cmp(kws[b.1])));
        for (pos, ki) in hits.into_iter().take(MAX_LABEL_ATTEMPTS) {
            if expired(deadline) {
                return (col.out, true);
            }
            let kw = kws[ki];
            let Some((sep, vstart, mut vend)) = match_after(text, pos + kw.len()) else {
                continue;
            };
            while vend > vstart && text[vend - 1] == b'.' {
                vend -= 1;
            }
            let v = &text[vstart..vend];
            if v.len() < 4
                || STOP.iter().any(|s| eq_ci(v, s))
                || STOP2.iter().any(|s| eq_ci(v, s))
                || eq_ci(v, STOP_EXAMPLE)
            {
                continue;
            }
            let free_kw = matches!(kw, b"bearer" | b"basic" | b"pin" | b"wifi");
            if !(sep
                || free_kw
                || (v.len() >= 6 && v.iter().any(|c| c.is_ascii_digit()))
                || v.len() >= 16)
            {
                continue;
            }
            if col.add(vstart, vend, 0) {
                return (col.out, false);
            }
        }
    }
    // 6. Generic assignments: label[:=]value(>=12 token-shaped)
    if text.contains(&b':') || text.contains(&b'=') {
        let mut i = 0;
        let mut steps = 0usize;
        while i < scan_len {
            steps += 1;
            if steps % 4096 == 1 && expired(deadline) {
                return (col.out, true);
            }
            let mut p = i;
            if matches!(text[p], b'"' | b'\'') {
                p += 1;
            }
            if p < scan_len && text[p].is_ascii_alphabetic() {
                let label_start = p;
                p += 1;
                let mut label_chars = 0;
                while p < scan_len
                    && label_chars < 40
                    && (text[p].is_ascii_alphanumeric() || matches!(text[p], b'_' | b'-' | b'.'))
                {
                    p += 1;
                    label_chars += 1;
                }
                if label_chars >= 1 {
                    let mut q = p;
                    if q < scan_len && matches!(text[q], b'"' | b'\'') {
                        q += 1;
                    }
                    while q < scan_len && is_space(text[q]) {
                        q += 1;
                    }
                    if q < scan_len && matches!(text[q], b':' | b'=') {
                        q += 1;
                        while q < scan_len && is_space(text[q]) {
                            q += 1;
                        }
                        if q < scan_len && matches!(text[q], b'"' | b'\'' | b'`') {
                            q += 1;
                        }
                        if q < scan_len && text[q].is_ascii_alphanumeric() {
                            let vstart = q;
                            let mut vend = q + 1;
                            while vend < scan_len
                                && (text[vend].is_ascii_alphanumeric()
                                    || matches!(
                                        text[vend],
                                        b'_' | b'-' | b'.' | b'+' | b'/' | b'~' | b'='
                                    ))
                            {
                                vend += 1;
                            }
                            if vend - vstart >= 12 {
                                if col.add(vstart, vend, 1) {
                                    return (col.out, false);
                                }
                                i = vend;
                                continue;
                            }
                        }
                    }
                }
                let _ = label_start;
            }
            i += 1;
        }
    }
    // 7. Long token-shaped strings: \S{14,} split on quotes/brackets/etc.
    {
        let mut pos = 0;
        let mut steps = 0usize;
        while pos < scan_len {
            steps += 1;
            if steps % 4096 == 1 && expired(deadline) {
                return (col.out, true);
            }
            if is_space(text[pos]) {
                pos += 1;
                continue;
            }
            let tok_start = pos;
            while pos < scan_len && !is_space(text[pos]) {
                pos += 1;
            }
            let tok_end = pos;
            if tok_end - tok_start < 14 {
                continue;
            }
            let mut part_start = tok_start;
            let mut j = tok_start;
            loop {
                let at_end = j == tok_end;
                let is_delim = !at_end
                    && matches!(
                        text[j],
                        b'"' | b'\''
                            | b'<'
                            | b'>'
                            | b'('
                            | b')'
                            | b'['
                            | b']'
                            | b'{'
                            | b'}'
                            | b'|'
                            | b'\\'
                    );
                if at_end || is_delim {
                    let (mut s, mut e) = (part_start, j);
                    while s < e && matches!(text[s], b',' | b';' | b':') {
                        s += 1;
                    }
                    while e > s && matches!(text[e - 1], b',' | b';' | b':') {
                        e -= 1;
                    }
                    let v = &text[s..e];
                    if v.len() >= 14
                        && (v.len() >= 20
                            || (v.iter().any(|c| c.is_ascii_digit())
                                && v.iter().any(|c| c.is_ascii_alphabetic())))
                        && v.iter().filter(|c| c.is_ascii_alphanumeric()).count() as f64
                            >= 0.55 * v.len() as f64
                        && col.add(s, e, 1)
                    {
                        return (col.out, false);
                    }
                    part_start = j + 1;
                    if at_end {
                        break;
                    }
                }
                j += 1;
            }
        }
    }
    (col.out, false)
}

pub(super) fn extract_candidates(text: &str, deadline: Option<Instant>) -> (Vec<Candidate>, bool) {
    extract(text.as_bytes(), deadline)
}
