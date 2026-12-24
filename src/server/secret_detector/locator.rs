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

fn exact_all(text: &str, value: &str, cap: &mut bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if value.is_empty() {
        return out;
    }
    let mut from = 0usize;
    while from <= text.len() {
        match text[from..].find(value) {
            Some(i) => {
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

fn sep_search(m: &Mapped, value: &str, cap: &mut bool) -> Vec<(usize, usize)> {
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
    for i in 0..=(stripped.len() - sv.len()) {
        if stripped[i..i + sv.len()] == sv[..] {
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
                    *cap = true;
                    break;
                }
            }
        }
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
fn unescape_segments(text: &str) -> Vec<Mapped> {
    let base = mapped_of(text);
    let mut main = Mapped {
        chars: Vec::new(),
        src: Vec::new(),
    };
    let mut i = 0usize;
    while i < base.chars.len() {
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
        let mut idx = 0usize;
        while idx < base.chars.len() {
            // parse one element at idx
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
            if let Some((v0, l0)) = elem(idx) {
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
                        }
                        None => break,
                    }
                }
                if elems.len() >= 8 && elems.iter().all(|&(v, _, _)| (32..127).contains(&v)) {
                    let mut seg = Mapped {
                        chars: Vec::new(),
                        src: Vec::new(),
                    };
                    for (v, s, e) in &elems {
                        if let Some(c) = char::from_u32(*v) {
                            seg.chars.push(c);
                            seg.src
                                .push((base.src[*s].0, base.src[e - 1].1, base.src[*s].2));
                        }
                    }
                    segs.push(seg);
                    idx = p;
                    continue;
                }
            }
            idx += 1;
        }
    }
    segs
}

fn mapped_exact(m: &Mapped, value: &str, cap: &mut bool) -> Vec<(usize, usize)> {
    let vc: Vec<char> = value.chars().collect();
    let mut out = Vec::new();
    if vc.is_empty() || m.chars.len() < vc.len() {
        return out;
    }
    for i in 0..=(m.chars.len() - vc.len()) {
        if m.chars[i..i + vc.len()] == vc[..] {
            let s = m.src[i].0;
            let e = m.src[i + vc.len() - 1].1;
            if s < e {
                out.push((s, e));
                if out.len() >= MAX_RANGES {
                    *cap = true;
                    break;
                }
            }
        }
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

fn fragment_cluster(text: &str, value: &str, incomplete: &mut bool) -> Vec<(usize, usize)> {
    let vc: Vec<char> = value.chars().collect();
    let frag = 8usize;
    // Bounded-work deviation: fragment fallback is O(len x text);
    // long values (PEM headers etc.) locate via exact/sep tiers.
    if vc.len() < frag || vc.len() > 128 {
        return Vec::new();
    }
    let mut occ: Vec<(usize, usize)> = Vec::new(); // (byte_start, value_pos)
    for i in 0..=(vc.len() - frag) {
        let piece: String = vc[i..i + frag].iter().collect();
        let mut cap = false;
        for (s, _) in exact_all(text, &piece, &mut cap) {
            occ.push((s, i));
            if occ.len() >= MAX_FRAGMENT_OCC {
                *incomplete = true;
                break;
            }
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
    let mut best: Option<(usize, usize)> = None;
    for a in 0..occ.len() {
        let mut covered = vec![false; vc.len()];
        let mut count = 0usize;
        for &(s, i) in &occ[a..] {
            if s - occ[a].0 > window {
                break;
            }
            for slot in &mut covered[i..i + frag] {
                if !*slot {
                    *slot = true;
                    count += 1;
                }
            }
            if count >= need {
                let hull = (
                    occ[a].0,
                    s + vc[i..i + frag].iter().map(|c| c.len_utf8()).sum::<usize>(),
                );
                if best.is_none_or(|b| hull.1 - hull.0 < b.1 - b.0) {
                    best = Some(hull);
                }
                break;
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
        let expired = |d: Option<Instant>| d.is_some_and(|x| Instant::now() >= x);
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        let mut cap = false;
        ranges.extend(exact_all(self.text, value, &mut cap));
        if self.mapped.is_none() {
            self.mapped = Some(mapped_of(self.text));
        }
        if let Some(m) = &self.mapped {
            ranges.extend(sep_search(m, value, &mut cap));
        }
        if expired(deadline) {
            timed_out = true;
            incomplete = true;
            return LocateResult {
                ranges: merge_ranges(ranges, &mut incomplete),
                incomplete,
                timed_out,
            };
        }
        if self.unescape.is_none() {
            self.unescape = Some(unescape_segments(self.text));
        }
        if let Some(segs) = &self.unescape {
            for seg in segs {
                ranges.extend(mapped_exact(seg, value, &mut cap));
                ranges.extend(sep_search(seg, value, &mut cap));
            }
        }
        if expired(deadline) {
            timed_out = true;
            incomplete = true;
            return LocateResult {
                ranges: merge_ranges(ranges, &mut incomplete),
                incomplete,
                timed_out,
            };
        }
        ranges.extend(encoded_all(self.text, value, deadline, &mut incomplete));
        if self.rot.is_none() {
            self.rot = Some(rot13(self.text));
        }
        if let Some(rot) = &self.rot {
            if rot != self.text {
                ranges.extend(exact_all(rot, value, &mut cap));
                let rm = mapped_of(rot);
                ranges.extend(sep_search(&rm, value, &mut cap));
            }
        }
        let rev: String = value.chars().rev().collect();
        if rev != value {
            ranges.extend(exact_all(self.text, &rev, &mut cap));
            if let Some(m) = &self.mapped {
                ranges.extend(sep_search(m, &rev, &mut cap));
            }
        }
        if cap {
            incomplete = true;
        }
        let mut merged = merge_ranges(ranges, &mut incomplete);
        if merged.is_empty() && !expired(deadline) {
            let frag = fragment_cluster(self.text, value, &mut incomplete);
            merged = merge_ranges(frag, &mut incomplete);
        }
        if expired(deadline) {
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
