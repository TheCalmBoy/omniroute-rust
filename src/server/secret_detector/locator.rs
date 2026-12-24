//! Tiered redact-by-value locator (otter-rust2/src/redact.rs,
//! harness-C complete mode), S1c: rechecked on union candidates by
//! `detect_spans` — only accepted candidates are located, ranges
//! overlapping V-protected spans are dropped there, and the
//! canonical candidate value is what wiring would vault/restore
//! (decoded/joined forms are masking-only, never support).
//! Given text and an accepted candidate value, find byte ranges to mask
//! even when the value is joined/escaped/encoded in the source.
//! Complete mode runs exact-all+sep, unescape, encoded, rot13 and
//! reverse tiers for every value (multi-form repeats), with the
//! coverage-gated fragment cluster only as fallback. Bounded by scan
//! window, occurrence/span caps and a deadline; truncation is reported
//! via `incomplete`, never silently. Candidate values are secret-shaped:
//! never log them.
use std::time::Instant;

pub const MAX_SCAN_BYTES: usize = 256 * 1024;
/// Hard cap on the value being located, enforced inside
/// `locate` itself (not just by callers): an over-cap value
/// returns no ranges with `incomplete = true`, never a
/// quadratic scan. Matches the canonical-value cap in
/// `detect_spans`.
pub const MAX_VALUE_CHARS: usize = 1024;
const MAX_RANGES: usize = 4096;
const MAX_ENCODED_SPANS: usize = 64;
const MAX_FRAGMENT_OCC: usize = 8192;

#[derive(Clone, Debug, Default)]
pub struct LocateResult {
    pub ranges: Vec<(usize, usize)>,
    pub incomplete: bool,
    pub timed_out: bool,
}

fn merge_ranges(mut ranges: Vec<(usize, usize)>, incomplete: &mut bool) -> Vec<(usize, usize)> {
    ranges.retain(|&(s, e)| s < e);
    ranges.sort_unstable();
    ranges.dedup();
    if ranges.len() > MAX_RANGES {
        *incomplete = true;
        ranges.truncate(MAX_RANGES);
    }
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges {
        match out.last_mut() {
            Some((_, pe)) if s <= *pe => *pe = (*pe).max(e),
            _ => out.push((s, e)),
        }
    }
    out
}

fn expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|d| Instant::now() >= d)
}

fn exact_all(
    text: &str,
    value: &str,
    cap: &mut bool,
    deadline: Option<Instant>,
    timed_out: &mut bool,
) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if value.is_empty() {
        return out;
    }
    let mut from = 0usize;
    let mut hits = 0usize;
    while from <= text.len() {
        // `find` itself is a linear substring search; the
        // deadline is rechecked between hits (a value repeated
        // everywhere must not run past it).
        if hits.is_multiple_of(1024) && expired(deadline) {
            *timed_out = true;
            break;
        }
        match text[from..].find(value) {
            Some(i) => {
                hits += 1;
                let s = from + i;
                out.push((s, s + value.len()));
                if out.len() >= MAX_RANGES {
                    *cap = true;
                    break;
                }
                from = s + 1;
                while from < text.len() && !text.is_char_boundary(from) {
                    from += 1;
                }
            }
            None => break,
        }
    }
    out
}

fn strip_ascii(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

/// Mapped text: chars with (src_byte_start, src_byte_end, src_char_idx).
struct Mapped {
    chars: Vec<char>,
    src: Vec<(usize, usize, usize)>,
}

fn mapped_of(text: &str) -> Mapped {
    let mut chars = Vec::new();
    let mut src = Vec::new();
    for (ci, (b, c)) in text.char_indices().enumerate() {
        chars.push(c);
        src.push((b, b + c.len_utf8(), ci));
    }
    Mapped { chars, src }
}

/// KMP substring search over char slices: O(hay + needle),
/// overlapping matches included. `on_match(start)` returns
/// false to stop early (range cap). The deadline is checked
/// inside the scan loop, not just between tiers, so a
/// pathological hay/needle pair cannot run past it; expiry
/// sets `timed_out` and stops.
fn kmp_search(
    hay: &[char],
    needle: &[char],
    deadline: Option<Instant>,
    timed_out: &mut bool,
    on_match: &mut dyn FnMut(usize) -> bool,
) {
    if needle.is_empty() || hay.len() < needle.len() {
        return;
    }
    // Prefix function: longest proper prefix that is also a
    // suffix, for each needle prefix.
    let mut pi = vec![0usize; needle.len()];
    let mut k = 0usize;
    for i in 1..needle.len() {
        while k > 0 && needle[i] != needle[k] {
            k = pi[k - 1];
        }
        if needle[i] == needle[k] {
            k += 1;
        }
        pi[i] = k;
    }
    let mut k = 0usize;
    for (i, &c) in hay.iter().enumerate() {
        if i.is_multiple_of(8192) && expired(deadline) {
            *timed_out = true;
            return;
        }
        while k > 0 && c != needle[k] {
            k = pi[k - 1];
        }
        if c == needle[k] {
            k += 1;
        }
        if k == needle.len() {
            if !on_match(i + 1 - needle.len()) {
                return;
            }
            k = pi[k - 1];
        }
    }
}

fn sep_search(
    m: &Mapped,
    value: &str,
    cap: &mut bool,
    deadline: Option<Instant>,
    timed_out: &mut bool,
) -> Vec<(usize, usize)> {
    let sv: Vec<char> = value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if sv.len() < 12 {
        return Vec::new();
    }
    let vlen = value.chars().count();
    let mut stripped: Vec<char> = Vec::new();
    let mut pos: Vec<usize> = Vec::new();
    for (i, &c) in m.chars.iter().enumerate() {
        if c.is_ascii_alphanumeric() {
            stripped.push(c);
            pos.push(i);
        }
    }
    let mut out = Vec::new();
    if stripped.len() < sv.len() {
        return out;
    }
    // Linear substring search over the stripped text; the
    // naive per-offset slice compare was O(text x value) on
    // e.g. 'a'*N against 'a'*1023 + 'b'.
    let mut capped = false;
    kmp_search(&stripped, &sv, deadline, timed_out, &mut |i| {
        let j = i + sv.len() - 1;
        let (s, _, sci) = m.src[pos[i]];
        let (_, e, eci) = m.src[pos[j]];
        let tspan = pos[j] - pos[i] + 1;
        let src_chars = eci.saturating_sub(sci) + 1;
        if s < e
            && tspan <= 3 * vlen + 16
            && (sv.len() as f64) / (tspan as f64) >= 0.34
            && src_chars <= 8 * vlen + 64
        {
            out.push((s, e));
            if out.len() >= MAX_RANGES {
                capped = true;
                return false;
            }
        }
        true
    });
    if capped {
        *cap = true;
    }
    out
}

fn homoglyph(c: char) -> char {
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
        '０'..='９' => char::from_u32(c as u32 - 0xFF10 + b'0' as u32).unwrap_or(c),
        'Ａ'..='Ｚ' => char::from_u32(c as u32 - 0xFF21 + b'A' as u32).unwrap_or(c),
        'ａ'..='ｚ' => char::from_u32(c as u32 - 0xFF41 + b'a' as u32).unwrap_or(c),
        _ => c,
    }
}

fn hex_val(c: char) -> Option<u32> {
    c.to_digit(16)
}

/// Try parse an escape at chars[i]; return (decoded char option, consumed).
fn parse_escape(chars: &[char], i: usize) -> Option<(Option<char>, usize)> {
    let get = |k: usize| chars.get(i + k).copied();
    // ANSI CSI
    if get(0) == Some('\x1b') && get(1) == Some('[') {
        let mut j = i + 2;
        while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == ';') {
            j += 1;
        }
        if j < chars.len() && chars[j].is_ascii_alphabetic() {
            return Some((None, j - i + 1));
        }
        return None;
    }
    // \\xNN \\uXXXX (double backslash) and \xNN \uXXXX
    for bs in [2usize, 1] {
        if (0..bs).all(|k| get(k) == Some('\\')) {
            match get(bs) {
                Some('x') => {
                    if let (Some(a), Some(b)) =
                        (get(bs + 1).and_then(hex_val), get(bs + 2).and_then(hex_val))
                    {
                        return Some((char::from_u32(a * 16 + b), bs + 3));
                    }
                }
                Some('u') => {
                    let mut v = 0u32;
                    let mut ok = true;
                    for k in 0..4 {
                        match get(bs + 1 + k).and_then(hex_val) {
                            Some(d) => v = v * 16 + d,
                            None => ok = false,
                        }
                    }
                    if ok {
                        return Some((char::from_u32(v), bs + 5));
                    }
                }
                _ => {}
            }
        }
    }
    // %NN
    if get(0) == Some('%') {
        if let (Some(a), Some(b)) = (get(1).and_then(hex_val), get(2).and_then(hex_val)) {
            return Some((char::from_u32(a * 16 + b), 3));
        }
    }
    // HTML entities
    if get(0) == Some('&') {
        let rest: String = chars[i..chars.len().min(i + 12)].iter().collect();
        for (ent, ch) in [
            ("&amp;", '&'),
            ("&quot;", '"'),
            ("&apos;", '\''),
            ("&lt;", '<'),
            ("&gt;", '>'),
        ] {
            if rest.starts_with(ent) {
                return Some((Some(ch), ent.len()));
            }
        }
        if rest.starts_with("&#x") || rest.starts_with("&#X") {
            if let Some(end) = rest.find(';') {
                if (4..=9).contains(&end) {
                    if let Ok(v) = u32::from_str_radix(&rest[3..end], 16) {
                        return Some((char::from_u32(v), end + 1));
                    }
                }
            }
        } else if rest.starts_with("&#") {
            if let Some(end) = rest.find(';') {
                if (3..=9).contains(&end) {
                    if let Ok(v) = rest[2..end].parse::<u32>() {
                        return Some((char::from_u32(v), end + 1));
                    }
                }
            }
        }
    }
    // simple escapes
    if get(0) == Some('\\') {
        let ch = match get(1) {
            Some('"') => Some('"'),
            Some('\'') => Some('\''),
            Some('\\') => Some('\\'),
            Some('/') => Some('/'),
            Some('b') => Some('\u{8}'),
            Some('f') => Some('\u{c}'),
            Some('n') => Some('\n'),
            Some('r') => Some('\r'),
            Some('t') => Some('\t'),
            _ => None,
        };
        if ch.is_some() {
            return Some((ch, 2));
        }
    }
    None
}

/// Unescape into segments (main text, then each byte/decimal array run).
/// Segments are searched independently: no cross-boundary matches.
/// Returns `(segments, timed_out)`; on deadline expiry the
/// segments are partial and the caller must not cache them as
/// complete. All scans are linear: a long array run is consumed
/// (or split into good sub-runs) in one pass, never rescanned
/// from each element.
fn unescape_segments(text: &str, deadline: Option<Instant>) -> (Vec<Mapped>, bool) {
    let base = mapped_of(text);
    let mut main = Mapped {
        chars: Vec::new(),
        src: Vec::new(),
    };
    let mut i = 0usize;
    while i < base.chars.len() {
        if i.is_multiple_of(8192) && expired(deadline) {
            return (vec![main], true);
        }
        if let Some((ch, consumed)) = parse_escape(&base.chars, i) {
            if let Some(c) = ch {
                if (32..127).contains(&(c as u32)) || c == '\n' || c == '\t' {
                    main.chars.push(c);
                    main.src
                        .push((base.src[i].0, base.src[i + consumed - 1].1, base.src[i].2));
                }
            }
            i += consumed;
            continue;
        }
        let c = base.chars[i];
        if matches!(
            c,
            '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}' | '\u{00ad}' | '\u{2060}' | '\0'
        ) {
            i += 1;
            continue;
        }
        main.chars.push(homoglyph(c));
        main.src.push(base.src[i]);
        i += 1;
    }
    let mut segs = vec![main];
    // byte / decimal arrays: (0xNN[, ]+){7,}0xNN and (\d{2,3}[, ]+){7,}\d{2,3}
    for hex_mode in [true, false] {
        // parse one element at p: (value, char length)
        let elem = |p: usize| -> Option<(u32, usize)> {
            if hex_mode {
                if base.chars.get(p) == Some(&'0')
                    && matches!(base.chars.get(p + 1), Some('x') | Some('X'))
                {
                    let mut v = 0u32;
                    let mut n = 0;
                    while n < 2 {
                        match base.chars.get(p + 2 + n).and_then(|c| hex_val(*c)) {
                            Some(d) => {
                                v = v * 16 + d;
                                n += 1;
                            }
                            None => break,
                        }
                    }
                    if n >= 1 {
                        return Some((v, 2 + n));
                    }
                }
                None
            } else {
                let mut v = 0u32;
                let mut n = 0;
                while n < 3 {
                    match base.chars.get(p + n).and_then(|c| c.to_digit(10)) {
                        Some(d) => {
                            v = v * 10 + d;
                            n += 1;
                        }
                        None => break,
                    }
                }
                if (2..=3).contains(&n) {
                    Some((v, n))
                } else {
                    None
                }
            }
        };
        let mut idx = 0usize;
        while idx < base.chars.len() {
            if idx.is_multiple_of(8192) && expired(deadline) {
                return (segs, true);
            }
            let Some((v0, l0)) = elem(idx) else {
                idx += 1;
                continue;
            };
            // One maximal run: elem ([,\s]+ elem)*
            let mut elems = vec![(v0, idx, idx + l0)];
            let mut p = idx + l0;
            loop {
                let mut q = p;
                let mut saw_sep = false;
                while q < base.chars.len()
                    && (base.chars[q].is_whitespace() || base.chars[q] == ',')
                {
                    saw_sep = true;
                    q += 1;
                }
                if !saw_sep {
                    break;
                }
                match elem(q) {
                    Some((v, l)) => {
                        elems.push((v, q, q + l));
                        p = q + l;
                        if elems.len().is_multiple_of(8192) && expired(deadline) {
                            return (segs, true);
                        }
                    }
                    None => break,
                }
            }
            if elems.len() < 8 {
                // Short run: an overlapping start inside it may
                // still form a run (e.g. "1234, 65, ..."), and
                // rescanning is bounded by the short run length.
                idx += 1;
                continue;
            }
            // Long run: emit each maximal sub-run of >= 8
            // printable values as a segment, then jump past the
            // whole run. (The old code rescanned the run from
            // every element when any value was unprintable —
            // "99, ".repeat(N) + "10" was O(N^2) — and emitted
            // only a suffix after the last bad value. Good
            // sub-runs alone are NOT a superset of that rescan:
            // a decimal run can also start inside a 3-digit
            // element, e.g. "165, 66, ..." contains the array
            // "65, 66, ..." starting one char in. The suffix
            // segments below cover those overlapping starts;
            // together they cover every start the rescan could
            // reach, and each segment is a genuine byte-array
            // occurrence, so this stays masking-only.)
            let mut run_start = 0usize;
            for k in 0..=elems.len() {
                let good = k < elems.len() && (32..127).contains(&elems[k].0);
                if !good {
                    if k - run_start >= 8 {
                        let mut seg = Mapped {
                            chars: Vec::new(),
                            src: Vec::new(),
                        };
                        for (v, s0, e0) in &elems[run_start..k] {
                            if let Some(c) = char::from_u32(*v) {
                                seg.chars.push(c);
                                seg.src.push((
                                    base.src[*s0].0,
                                    base.src[e0 - 1].1,
                                    base.src[*s0].2,
                                ));
                            }
                        }
                        segs.push(seg);
                    }
                    run_start = k + 1;
                }
            }
            if !hex_mode {
                // Overlapping decimal starts: a 3-digit element
                // that is itself unprintable (> 126) may still
                // hide a printable 2-digit suffix ("165" -> 65
                // = 'A'); a rescan starting one char into the
                // element parses that suffix followed by the
                // next elements. Emit suffix + the following
                // good sub-run as its own segment when the
                // total reaches 8, sourced from elem_start + 1.
                // Linear: each scan stops at the next bad
                // element, so the good runs scanned (and copied)
                // for distinct bad elements are disjoint — only
                // the bad element immediately before a good run
                // scans it, consecutive bad elements scan none.
                for k in 0..elems.len() {
                    let (v, s0, e0) = elems[k];
                    if e0 - s0 != 3 || v <= 126 {
                        continue;
                    }
                    let suffix = v % 100;
                    if !(32..127).contains(&suffix) {
                        continue;
                    }
                    let mut end = k + 1;
                    while end < elems.len() && (32..127).contains(&elems[end].0) {
                        end += 1;
                    }
                    // Total = 1 suffix + (end - k - 1) following.
                    if end - k < 8 {
                        continue;
                    }
                    let mut seg = Mapped {
                        chars: Vec::new(),
                        src: Vec::new(),
                    };
                    if let Some(c) = char::from_u32(suffix) {
                        seg.chars.push(c);
                        seg.src
                            .push((base.src[s0 + 1].0, base.src[e0 - 1].1, base.src[s0 + 1].2));
                    }
                    for (v, s0, e0) in &elems[k + 1..end] {
                        if let Some(c) = char::from_u32(*v) {
                            seg.chars.push(c);
                            seg.src
                                .push((base.src[*s0].0, base.src[e0 - 1].1, base.src[*s0].2));
                        }
                    }
                    segs.push(seg);
                }
            }
            idx = p;
        }
    }
    (segs, false)
}

fn mapped_exact(
    m: &Mapped,
    value: &str,
    cap: &mut bool,
    deadline: Option<Instant>,
    timed_out: &mut bool,
) -> Vec<(usize, usize)> {
    let vc: Vec<char> = value.chars().collect();
    let mut out = Vec::new();
    if vc.is_empty() || m.chars.len() < vc.len() {
        return out;
    }
    // Linear KMP search; the naive per-offset slice compare
    // was O(text x value).
    let mut capped = false;
    kmp_search(&m.chars, &vc, deadline, timed_out, &mut |i| {
        let s = m.src[i].0;
        let e = m.src[i + vc.len() - 1].1;
        if s < e {
            out.push((s, e));
            if out.len() >= MAX_RANGES {
                capped = true;
                return false;
            }
        }
        true
    });
    if capped {
        *cap = true;
    }
    out
}

// ------------------------------------------------------------- encoded
fn b64_val(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

fn b64_decode(s: &[u8]) -> Option<Vec<u8>> {
    let core: Vec<u8> = s.iter().copied().filter(|&c| c != b'=').collect();
    if core.len() < 16 || core.iter().any(|&c| b64_val(c).is_none()) {
        return None;
    }
    let mut out = Vec::with_capacity(core.len() * 3 / 4 + 3);
    let mut acc = 0u32;
    let mut nbits = 0u32;
    for &c in &core {
        acc = (acc << 6) | b64_val(c)? as u32;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push((acc >> nbits) as u8);
        }
    }
    Some(out)
}

fn b32_decode(s: &[u8]) -> Option<Vec<u8>> {
    let core: Vec<u8> = s.iter().copied().filter(|&c| c != b'=').collect();
    if core.len() < 16 {
        return None;
    }
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut nbits = 0u32;
    for &c in &core {
        let v = match c.to_ascii_uppercase() {
            b'A'..=b'Z' => c.to_ascii_uppercase() - b'A',
            b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        acc = (acc << 5) | v as u32;
        nbits += 5;
        if nbits >= 8 {
            nbits -= 8;
            out.push((acc >> nbits) as u8);
        }
    }
    Some(out)
}

fn hex_decode(s: &[u8]) -> Option<Vec<u8>> {
    if s.len() < 16 || !s.len().is_multiple_of(2) || !s.iter().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for pair in s.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
    }
    Some(out)
}

fn percent_decode(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%' && i + 2 < chars.len() {
            if let (Some(a), Some(b)) = (hex_val(chars[i + 1]), hex_val(chars[i + 2])) {
                if let Some(c) = char::from_u32(a * 16 + b) {
                    out.push(c);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn decode_once(span: &str, depth: usize, out: &mut Vec<String>) {
    if depth > 2 {
        return;
    }
    let s = span.trim().trim_matches(|c| c == '"' || c == '\'');
    // label=value form, iterative depth cap (no recursion blowup)
    if let Some(eq) = s.find('=') {
        let (label, rest) = s.split_at(eq);
        if !label.is_empty()
            && label.len() <= 31
            && label
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
            && label
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            decode_once(&rest[1..], depth + 1, out);
        }
    }
    let core = s.trim_end_matches('=');
    for raw in [
        hex_decode(core.as_bytes()),
        b64_decode(core.as_bytes()),
        b32_decode(core.as_bytes()),
    ] {
        if let Some(Ok(dec)) = raw.map(String::from_utf8) {
            if dec.chars().count() >= 4
                && dec.chars().filter(|c| !c.is_control()).count() as f64
                    >= 0.95 * dec.chars().count() as f64
            {
                out.push(dec);
            }
        }
    }
}

fn contains_value(dec: &str, value: &str) -> bool {
    if dec.contains(value) {
        return true;
    }
    let sv = strip_ascii(value);
    sv.len() >= 12 && strip_ascii(dec).contains(&sv)
}

fn encoded_spans(text: &str) -> (Vec<(String, usize, usize)>, bool) {
    let bytes = text.as_bytes();
    let mut spans: Vec<(String, usize, usize)> = Vec::new();
    let mut i = 0usize;
    let is_span =
        |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'=' | b'_' | b'%' | b'-');
    while i < bytes.len() {
        if is_span(bytes[i]) {
            let s = i;
            while i < bytes.len() && is_span(bytes[i]) {
                i += 1;
            }
            if i - s >= 16 {
                let e = i.min(s + 4096);
                spans.push((text[s..e].to_string(), s, e));
            }
        } else {
            i += 1;
        }
    }
    // wrapped base64: lines of >=16 joined by newline, last >=8
    let mut line_start = 0usize;
    let lines: Vec<(usize, usize)> = text
        .split_inclusive('\n')
        .map(|l| {
            let s = line_start;
            line_start += l.len();
            (s, s + l.trim_end_matches('\n').len())
        })
        .collect();
    let b64ish = |s: &str| {
        s.len() >= 16
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'='))
    };
    let mut k = 0usize;
    while k < lines.len() {
        if b64ish(&text[lines[k].0..lines[k].1]) {
            let mut j = k;
            while j + 1 < lines.len() {
                let (s, e) = lines[j + 1];
                let seg = &text[s..e];
                if seg.len() >= 8
                    && seg
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'='))
                {
                    j += 1;
                    if seg.len() < 16 {
                        break;
                    }
                } else {
                    break;
                }
            }
            if j > k {
                let joined: String = lines[k..=j].iter().map(|&(s, e)| &text[s..e]).collect();
                spans.push((joined, lines[k].0, lines[j].1));
            }
            k = j + 1;
        } else {
            k += 1;
        }
    }
    // Prioritize longer spans (real payloads) over decoys, cap total.
    spans.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
    let truncated = spans.len() > MAX_ENCODED_SPANS;
    spans.truncate(MAX_ENCODED_SPANS);
    (spans, truncated)
}

fn encoded_all(
    text: &str,
    value: &str,
    deadline: Option<Instant>,
    incomplete: &mut bool,
) -> Vec<(usize, usize)> {
    let (spans, truncated) = encoded_spans(text);
    if truncated {
        *incomplete = true;
    }
    let mut out = Vec::new();
    for (span, s, e) in spans {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            *incomplete = true;
            break;
        }
        let mut frontier = vec![span];
        let mut hit = false;
        for depth in 0..2 {
            let mut next: Vec<String> = Vec::new();
            for sp in &frontier {
                let mut decs = Vec::new();
                decode_once(sp, 0, &mut decs);
                if sp.contains('%') {
                    decs.push(percent_decode(sp));
                }
                for dec in decs {
                    if contains_value(&dec, value) {
                        hit = true;
                    }
                    if depth == 0 {
                        // inner encoded spans, bounded
                        let (inner, _) = encoded_spans(&dec);
                        for (isp, _, _) in inner.into_iter().take(4) {
                            next.push(isp);
                        }
                        if dec.contains('%') {
                            next.push(dec);
                        }
                    }
                }
            }
            frontier = next.into_iter().take(8).collect();
            if hit {
                break;
            }
        }
        if hit {
            out.push((s, e));
        }
    }
    out
}

fn rot13(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            'A'..='Z' => {
                char::from_u32((c as u32 - b'A' as u32 + 13) % 26 + b'A' as u32).unwrap_or(c)
            }
            'a'..='z' => {
                char::from_u32((c as u32 - b'a' as u32 + 13) % 26 + b'a' as u32).unwrap_or(c)
            }
            _ => c,
        })
        .collect()
}

fn fragment_cluster(
    text: &str,
    value: &str,
    incomplete: &mut bool,
    deadline: Option<Instant>,
    timed_out: &mut bool,
) -> Vec<(usize, usize)> {
    let vc: Vec<char> = value.chars().collect();
    let frag = 8usize;
    // Bounded-work deviation: fragment fallback is O(len x text);
    // long values (PEM headers etc.) locate via exact/sep tiers.
    if vc.len() < frag || vc.len() > 128 {
        return Vec::new();
    }
    let mut occ: Vec<(usize, usize)> = Vec::new(); // (byte_start, value_pos)
    for i in 0..=(vc.len() - frag) {
        if expired(deadline) {
            *timed_out = true;
            *incomplete = true;
            return Vec::new();
        }
        let piece: String = vc[i..i + frag].iter().collect();
        let mut cap = false;
        for (s, _) in exact_all(text, &piece, &mut cap, deadline, timed_out) {
            occ.push((s, i));
            if occ.len() >= MAX_FRAGMENT_OCC {
                *incomplete = true;
                break;
            }
        }
        if *timed_out {
            *incomplete = true;
            return Vec::new();
        }
        if occ.len() >= MAX_FRAGMENT_OCC {
            break;
        }
    }
    if occ.is_empty() {
        return Vec::new();
    }
    occ.sort_unstable();
    let need = (0.6 * vc.len() as f64).ceil() as usize;
    let window = 2 * value.len();
    // Sliding window over occurrences sorted by start: for
    // each left occurrence, the first right occurrence whose
    // fragments cover `need` value chars gives that left's
    // hull; the right pointer only moves forward as left
    // advances (removing the left fragment cannot lower the
    // right needed), so this is O(occ x frag), not O(occ^2)
    // with a fresh coverage vec per left.
    let mut best: Option<(usize, usize)> = None;
    let mut cover = vec![0usize; vc.len()];
    let mut covered = 0usize;
    let mut right: Option<usize> = None; // last included index
    for a in 0..occ.len() {
        if a.is_multiple_of(1024) && expired(deadline) {
            *timed_out = true;
            *incomplete = true;
            break;
        }
        // Extend right until covered or window exhausted.
        loop {
            if covered >= need {
                break;
            }
            let next = right.map_or(a, |r| r + 1);
            if next >= occ.len() || occ[next].0 - occ[a].0 > window {
                break;
            }
            let i = occ[next].1;
            for slot in &mut cover[i..i + frag] {
                if *slot == 0 {
                    covered += 1;
                }
                *slot += 1;
            }
            right = Some(next);
        }
        if covered >= need {
            if let Some(r) = right {
                let i = occ[r].1;
                let hull = (
                    occ[a].0,
                    occ[r].0 + vc[i..i + frag].iter().map(|c| c.len_utf8()).sum::<usize>(),
                );
                if best.is_none_or(|b| hull.1 - hull.0 < b.1 - b.0) {
                    best = Some(hull);
                }
            }
        }
        // Slide left past occ[a] before the next iteration.
        match right {
            Some(r) if r >= a => {
                let i = occ[a].1;
                for slot in &mut cover[i..i + frag] {
                    *slot -= 1;
                    if *slot == 0 {
                        covered -= 1;
                    }
                }
            }
            _ => {
                // Nothing included for this left (window empty
                // or right fell behind); reset for the next.
                right = None;
                covered = 0;
                cover.iter_mut().for_each(|c| *c = 0);
            }
        }
    }
    best.into_iter().collect()
}

/// Shared-index locator for one text; locate many values.
pub struct Locator<'a> {
    text: &'a str,
    window_end: usize,
    truncated: bool,
    mapped: Option<Mapped>,
    unescape: Option<Vec<Mapped>>,
    rot: Option<String>,
}

impl<'a> Locator<'a> {
    pub fn new(text: &'a str) -> Self {
        let mut end = text.len().min(MAX_SCAN_BYTES);
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        Self {
            text: &text[..end],
            window_end: end,
            truncated: end < text.len(),
            mapped: None,
            unescape: None,
            rot: None,
        }
    }

    pub fn window_end(&self) -> usize {
        self.window_end
    }

    /// Complete-mode locate: all tiers, fragment fallback only.
    /// The value cap and the deadline are enforced here, inside
    /// every tier's scan loop, so no caller can trigger an
    /// unbounded or deadline-blind search: expiry returns the
    /// ranges found so far with `timed_out`/`incomplete` set.
    pub fn locate(&mut self, value: &str, deadline: Option<Instant>) -> LocateResult {
        let mut incomplete = self.truncated;
        let mut timed_out = false;
        if value.is_empty() {
            return LocateResult {
                ranges: Vec::new(),
                incomplete,
                timed_out,
            };
        }
        if value.chars().take(MAX_VALUE_CHARS + 1).count() > MAX_VALUE_CHARS {
            // Over-cap value: reported, never scanned for.
            return LocateResult {
                ranges: Vec::new(),
                incomplete: true,
                timed_out,
            };
        }
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        let mut cap = false;
        ranges.extend(exact_all(
            self.text,
            value,
            &mut cap,
            deadline,
            &mut timed_out,
        ));
        if self.mapped.is_none() && !timed_out && !expired(deadline) {
            self.mapped = Some(mapped_of(self.text));
        }
        if let Some(m) = &self.mapped {
            ranges.extend(sep_search(m, value, &mut cap, deadline, &mut timed_out));
        }
        if timed_out || expired(deadline) {
            return LocateResult {
                ranges: merge_ranges(ranges, &mut incomplete),
                incomplete: true,
                timed_out: true,
            };
        }
        // Unescape segments are cached only when built
        // complete; a deadline-truncated build is used for
        // this call only and rebuilt next time.
        let mut fresh_segs: Option<Vec<Mapped>> = None;
        if self.unescape.is_none() {
            let (built, build_timed_out) = unescape_segments(self.text, deadline);
            if build_timed_out {
                timed_out = true;
                fresh_segs = Some(built);
            } else {
                self.unescape = Some(built);
            }
        }
        let segs: &[Mapped] = match (&fresh_segs, &self.unescape) {
            (Some(fresh), _) => fresh,
            (None, Some(cached)) => cached,
            (None, None) => &[],
        };
        for seg in segs {
            ranges.extend(mapped_exact(seg, value, &mut cap, deadline, &mut timed_out));
            if timed_out {
                break;
            }
            ranges.extend(sep_search(seg, value, &mut cap, deadline, &mut timed_out));
            if timed_out {
                break;
            }
        }
        if timed_out || expired(deadline) {
            return LocateResult {
                ranges: merge_ranges(ranges, &mut incomplete),
                incomplete: true,
                timed_out: true,
            };
        }
        ranges.extend(encoded_all(self.text, value, deadline, &mut incomplete));
        if expired(deadline) {
            return LocateResult {
                ranges: merge_ranges(ranges, &mut incomplete),
                incomplete: true,
                timed_out: true,
            };
        }
        if self.rot.is_none() {
            self.rot = Some(rot13(self.text));
        }
        if let Some(rot) = &self.rot {
            if rot != self.text {
                ranges.extend(exact_all(rot, value, &mut cap, deadline, &mut timed_out));
                if !timed_out {
                    let rm = mapped_of(rot);
                    ranges.extend(sep_search(&rm, value, &mut cap, deadline, &mut timed_out));
                }
            }
        }
        if timed_out || expired(deadline) {
            return LocateResult {
                ranges: merge_ranges(ranges, &mut incomplete),
                incomplete: true,
                timed_out: true,
            };
        }
        let rev: String = value.chars().rev().collect();
        if rev != value {
            ranges.extend(exact_all(
                self.text,
                &rev,
                &mut cap,
                deadline,
                &mut timed_out,
            ));
            if !timed_out {
                if let Some(m) = &self.mapped {
                    ranges.extend(sep_search(m, &rev, &mut cap, deadline, &mut timed_out));
                }
            }
        }
        if cap {
            incomplete = true;
        }
        let mut merged = merge_ranges(ranges, &mut incomplete);
        if merged.is_empty() && !timed_out && !expired(deadline) {
            let frag =
                fragment_cluster(self.text, value, &mut incomplete, deadline, &mut timed_out);
            merged = merge_ranges(frag, &mut incomplete);
        }
        if timed_out || expired(deadline) {
            timed_out = true;
            incomplete = true;
        }
        LocateResult {
            ranges: merged,
            incomplete,
            timed_out,
        }
    }
}
pub fn locate_tiered(text: &str, value: &str, deadline: Option<Instant>) -> LocateResult {
    Locator::new(text).locate(value, deadline)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(text: &str, value: &str) -> Vec<(usize, usize)> {
        locate_tiered(text, value, None).ranges
    }

    #[test]
    fn exact_and_joined_and_encoded() {
        let text = "pw is Alpha12345Beta and again Alpha12345Beta end";
        let r = ranges(text, "Alpha12345Beta");
        assert_eq!(r.len(), 2);
        for (s, e) in &r {
            assert_eq!(&text[*s..*e], "Alpha12345Beta");
        }
        // separator-joined form
        let text = "token: Alpha-12345-Beta-67890 done";
        let r = ranges(text, "Alpha12345Beta67890");
        assert_eq!(r.len(), 1, "{r:?}");
        assert_eq!(&text[r[0].0..r[0].1], "Alpha-12345-Beta-67890");
        // base64-encoded form (synthetic value)
        let text = "blob QWxwaGExMjM0NUJldGE2Nzg5MA== end";
        let r = ranges(text, "Alpha12345Beta67890");
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(text[r[0].0..r[0].1].starts_with("QWxw"));
        // absent value: no ranges, not incomplete on small text
        let res = locate_tiered("plain prose", "NoSuchValue123", None);
        assert!(res.ranges.is_empty() && !res.incomplete);
        // escaped form
        let text = r#"{"k": "Alpha\u00312345Beta67890"}"#;
        let r = ranges(text, "Alpha12345Beta67890");
        assert_eq!(r.len(), 1, "{r:?}");
    }

    #[test]
    fn array_run_rescan_is_linear_timed() {
        // Eli BLOCK #347 HIGH2: "99, ".repeat(N) + "10" made
        // unescape_segments rescan the whole decimal run from
        // every element (one unprintable value at the end
        // failed the all-printable check): O(N^2). Hex form
        // likewise. Both must now complete in one pass.
        for text in [
            "99, ".repeat(20_000) + "10",
            "0x63, ".repeat(20_000) + "0x0a",
            "99, ".repeat(20_000) + "98",
        ] {
            let start = Instant::now();
            let res = locate_tiered(&text, "Alpha12345Beta", None);
            assert!(
                start.elapsed() < std::time::Duration::from_secs(5),
                "array run scan took {:?}",
                start.elapsed()
            );
            assert!(res.ranges.is_empty(), "{res:?}");
        }
        // A genuine decimal byte array still locates, and a
        // good sub-run after a bad value is found too.
        let codes: Vec<String> = "Alpha12345Beta".bytes().map(|b| b.to_string()).collect();
        let text = format!("arr = [{}]", codes.join(", "));
        let r = ranges(&text, "Alpha12345Beta");
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(text[r[0].0..r[0].1].starts_with("65"));
        let text = format!("10, {}", codes.join(", "));
        let r = ranges(&text, "Alpha12345Beta");
        assert_eq!(r.len(), 1, "sub-run after bad value: {r:?}");
        // Hex byte array form.
        let hex: Vec<String> = "Alpha12345Beta"
            .bytes()
            .map(|b| format!("0x{b:02x}"))
            .collect();
        let text = format!("arr = [{}]", hex.join(", "));
        let r = ranges(&text, "Alpha12345Beta");
        assert_eq!(r.len(), 1, "hex array: {r:?}");
    }

    #[test]
    fn decimal_array_overlapping_start_not_lost() {
        // Eli BLOCK #347 round 2: the maximal run starting at
        // "165" is unprintable at its head and its good sub-run
        // (66..=72) is only 7 long, but the overlapping start
        // one char in parses "65, 66, ..., 72" = "ABCDEFGH".
        // It must be masked, sourced from the suffix, and not
        // reported incomplete.
        let text = "165, 66, 67, 68, 69, 70, 71, 72";
        let res = locate_tiered(text, "ABCDEFGH", None);
        assert_eq!(res.ranges, vec![(1, text.len())], "{res:?}");
        assert!(!res.incomplete, "{res:?}");
        assert_eq!(&text[res.ranges[0].0..res.ranges[0].1], &text[1..]);
        // Longer form: the good sub-run alone (66..=73) reaches
        // 8 and would mask only "BCDEFGHI"; the overlapping
        // segment must restore the leading 'A' (65) so the
        // whole "ABCDEFGHI" occurrence is covered.
        let text = "165, 66, 67, 68, 69, 70, 71, 72, 73";
        let res = locate_tiered(text, "ABCDEFGHI", None);
        assert_eq!(res.ranges, vec![(1, text.len())], "{res:?}");
        assert!(!res.incomplete, "{res:?}");
    }

    #[test]
    fn sep_and_mapped_search_linear_timed() {
        // Naive per-offset slice compare was O(text x value):
        // 'a'*N against 'a'*1023 + 'b' (value at the cap).
        let text = "a".repeat(200_000);
        let value = "a".repeat(MAX_VALUE_CHARS - 1) + "b";
        let start = Instant::now();
        let res = locate_tiered(&text, &value, None);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "sep/mapped scan took {:?}",
            start.elapsed()
        );
        assert!(res.ranges.is_empty(), "{res:?}");
        // Overlapping matches still all found (KMP): value
        // repeated with overlap in separator-joined form.
        let text = "Alpha-12345-Beta-67890 and Alpha12345Beta67890";
        let r = ranges(text, "Alpha12345Beta67890");
        assert_eq!(r.len(), 2, "{r:?}");
    }

    #[test]
    fn value_cap_enforced_inside_locate() {
        // Over-cap values are reported incomplete, never
        // scanned for, however long they are.
        let text = "a".repeat(10_000);
        for value in ["a".repeat(MAX_VALUE_CHARS + 1), "a".repeat(100_000)] {
            let start = Instant::now();
            let res = locate_tiered(&text, &value, None);
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
            assert!(res.ranges.is_empty(), "{res:?}");
            assert!(res.incomplete, "over-cap must report: {res:?}");
            assert!(!res.timed_out);
        }
        // At-cap value still locates.
        let value = "Ab1".repeat(341) + "x";
        assert_eq!(value.chars().count(), MAX_VALUE_CHARS);
        let text = format!("k = {value} end");
        let r = ranges(&text, &value);
        assert_eq!(r.len(), 1, "{r:?}");
    }

    #[test]
    fn deadline_checked_inside_scan_loops() {
        // Expired deadline: locate stops inside the first
        // tier, reports timed_out, and returns fast even on a
        // pathological text/value pair.
        let text = "a".repeat(200_000);
        let value = "a".repeat(500) + "b";
        let start = Instant::now();
        let res = locate_tiered(
            &text,
            &value,
            Some(Instant::now() - std::time::Duration::from_millis(1)),
        );
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        assert!(res.timed_out, "{res:?}");
        assert!(res.incomplete, "{res:?}");
        // Deadline expiring mid-scan (array-run text) also
        // reports instead of running to completion blind.
        let text = "99, ".repeat(60_000) + "10";
        let start = Instant::now();
        let res = locate_tiered(
            &text,
            "Alpha12345Beta",
            Some(Instant::now() + std::time::Duration::from_millis(1)),
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "deadline-blind scan took {:?}",
            start.elapsed()
        );
        assert!(res.incomplete || res.ranges.is_empty(), "{res:?}");
    }

    #[test]
    fn deadline_and_pathological_bounded() {
        let text = "x".repeat(300_000);
        let res = locate_tiered(
            &text,
            "Alpha12345Beta",
            Some(Instant::now() - std::time::Duration::from_millis(1)),
        );
        assert!(res.incomplete, "scan truncation/deadline must report");
        // repeated value caps ranges
        let text = "Alpha12345 ".repeat(10_000);
        let res = locate_tiered(&text, "Alpha12345", None);
        assert!(res.ranges.len() <= MAX_RANGES);
    }
}
