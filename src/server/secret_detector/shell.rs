//! Deterministic shell signals for the F2 band: port of round2
//! predict.py `_rule`/`_placeholderish` (via goblin-rust rules.rs,
//! byte-level; ASCII exact, unicode approximated) plus the
//! band_common/pools support definition. Placeholder/example veto
//! first, then publishable/public/hash/id vetoes, then narrow
//! overrides. `classify` is what S1b's `F2Signals` consumes:
//! veto iff rule score is exactly 0.0 (whether that veto is hard
//! or rescue-eligible ID-family, and veto vs fail-open when no
//! score exists, is S1b's `F2Outcome` call — the shell only
//! reports the reason); support iff a secret-context
//! keyword appears anywhere in the before-context, or a known
//! prefix, or candidate entropy >= 4.0 (pools.py `support`).

fn eq_ci(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.eq_ignore_ascii_case(y))
}
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty()
        || (hay.len() >= needle.len() && hay.windows(needle.len()).any(|w| w == needle))
}
fn contains_ci(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty()
        || (hay.len() >= needle.len() && hay.windows(needle.len()).any(|w| eq_ci(w, needle)))
}
fn any_contains_ci(hay: &[u8], needles: &[&[u8]]) -> bool {
    needles.iter().any(|n| contains_ci(hay, n))
}
fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c | 0x1c..=0x1f)
}
fn lower_vec(b: &[u8]) -> Vec<u8> {
    b.iter().map(|c| c.to_ascii_lowercase()).collect()
}

/// Char count / char entropy: Python `len`/`_entropy` are over
/// chars, and threshold checks must not count UTF-8 bytes (a
/// 10-char candidate with a 3-byte ellipsis is not len 12).
fn char_len(s: &[u8]) -> usize {
    String::from_utf8_lossy(s).chars().count()
}
fn entropy_chars(s: &[u8]) -> f64 {
    let text = String::from_utf8_lossy(s);
    let mut counts: std::collections::HashMap<char, u32> = std::collections::HashMap::new();
    let mut n = 0usize;
    for c in text.chars() {
        *counts.entry(c).or_insert(0) += 1;
        n += 1;
    }
    if n == 0 {
        return 0.0;
    }
    let n = n as f64;
    counts
        .values()
        .map(|&c| {
            let p = c as f64 / n;
            -p * p.log2()
        })
        .sum()
}

pub const PLACE: [&[u8]; 51] = [
    b"example",
    b"placeholder",
    b"changeme",
    b"change_me",
    b"redacted",
    b"your_",
    b"your-",
    b"yourkey",
    b"insert",
    b"replace_me",
    b"replace-",
    b"dummy",
    b"sample",
    b"fake",
    b"mock",
    b"xxxx",
    b"todo",
    b"test123",
    b"abc123",
    b"letmein",
    b"password123",
    b"os.environ",
    b"getenv",
    b"process.env",
    b"not_a_real",
    b"notareal",
    b"lorem",
    b"foobar",
    b"hunter2",
    b"demo_key",
    b"demo-key",
    b"masked",
    b"sk-...",
    b"****",
    "••••".as_bytes(),
    b"1234567890abcdef",
    b"abcdefghij",
    b"qwerty123",
    b"admin123",
    b"default_password",
    b"temp_password",
    b"temporary_password",
    b"...",
    b"vault:",
    b"op://",
    b"env[",
    b"secrets.",
    b"getenv(",
    b"undefined",
    b"null_value",
    b"none_value",
];

const PLACE_EXACT: [&[u8]; 33] = [
    b"changeme",
    b"password",
    b"password1",
    b"password123",
    b"letmein",
    b"hunter2",
    b"qwerty",
    b"123456",
    b"12345678",
    b"123456789",
    b"admin",
    b"secret",
    b"test",
    b"demo",
    b"example",
    b"placeholder",
    b"redacted",
    b"null",
    b"none",
    b"undefined",
    b"todo",
    b"xxx",
    b"your_key",
    b"yourkey",
    b"insert_here",
    b"replace_me",
    b"n/a",
    b"na",
    b"tbd",
    b"unknown",
    b"missing",
    b"required",
    b"unset",
];

pub const PUBLIC_PREFIX: [&[u8]; 10] = [
    b"pk_live_",
    b"pk_test_",
    b"pk-",
    b"pk_",
    b"pub_",
    b"public_",
    b"client_",
    b"app_",
    b"site_",
    b"anon_",
];

pub const KNOWN_PREFIX: [&[u8]; 40] = [
    b"sk-ant-",
    b"sk-or-v1-",
    b"sk-proj-",
    b"sk_live_",
    b"sk_test_",
    b"sk-",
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
    b"dop_v1_",
    b"npm_",
    b"pypi-",
    b"SG.",
    b"sq0atp-",
    b"sq0csp-",
    b"shpat_",
    b"lin_api_",
    b"sbp_",
    b"nvapi-",
    b"sk_live",
    b"rk_live",
];
// Python _KNOWN_PREFIX has 38 entries (no nvapi-, no bare sk_live/rk_live);
// only the first 38 are used for parity.
pub const KNOWN_PREFIX_USED: usize = 38;

pub const SECRET_CTX: [&[u8]; 24] = [
    b"secret",
    b"password",
    b"passwd",
    b"pwd",
    b"passphrase",
    b"api_key",
    b"apikey",
    b"api key",
    b"access_token",
    b"auth_token",
    b"refresh_token",
    b"private",
    b"credential",
    b"signing",
    b"encryption",
    b"master_key",
    b"bearer",
    b"client_secret",
    b"api-key",
    b"x-api-key",
    b"session_key",
    b"service_key",
    b"webhook_secret",
    b"auth_token",
];
// Python lists auth_token twice (24 entries, 23 unique); duplicates harmless.

pub const PUBLIC_CTX: [&[u8]; 45] = [
    b"client_id",
    b"clientid",
    b"app_id",
    b"user_id",
    b"account_id",
    b"public",
    b"publishable",
    b"site_key",
    b"anon_key",
    b"hash",
    b"sha256",
    b"sha1",
    b"sha512",
    b"md5",
    b"checksum",
    b"etag",
    b"fingerprint",
    b"digest",
    b"uuid",
    b"request_id",
    b"trace_id",
    b"session_id",
    b"order_id",
    b"commit",
    b"tracking",
    b"measurement",
    b"analytics",
    b"project_id",
    b"tenant_id",
    b"workspace_id",
    b"device_id",
    b"install_id",
    b"customer_id",
    b"invoice_id",
    b"span_id",
    b"message_id",
    b"event_id",
    b"record_id",
    b"guid",
    b"public_key",
    b"publickey",
    b"oauth_client",
    b"campaign_id",
    b"client_id",
    b"app_id",
];
// Python _PUBLIC_CTX has 43 unique entries; last two above are duplicates
// kept only to size the array -- dedupe not needed for contains checks.

pub const EXAMPLE_CTX: [&[u8]; 15] = [
    b"example",
    b"placeholder",
    b"sample",
    b"demo",
    b"documentation",
    b"docs",
    b"tutorial",
    b"for instance",
    b"e.g.",
    b"mock",
    b"fake",
    b"dummy",
    b"test fixture",
    b"fixture",
    b"example",
];

const WORDY_MARKERS: [&[u8]; 24] = [
    b"your",
    b"enter",
    b"insert",
    b"replace",
    b"example",
    b"sample",
    b"demo",
    b"test",
    b"fake",
    b"dummy",
    b"mock",
    b"placeholder",
    b"here",
    b"todo",
    b"changeme",
    b"redacted",
    b"goes",
    b"put",
    b"add",
    b"set",
    b"use",
    b"the",
    b"my",
    b"a",
];
// Python also has "an" (25). Checked via WORDY_AN below.
const WORDY_AN: &[u8] = b"an";

fn wordy_placeholder(v: &[u8]) -> bool {
    let low = lower_vec(v);
    let segs: Vec<&[u8]> = low
        .split(|&c| matches!(c, b'_' | b'-' | b'.'))
        .filter(|s| !s.is_empty())
        .collect();
    if segs.len() < 2 {
        return false;
    }
    if !segs
        .iter()
        .all(|s| s.iter().all(|c| c.is_ascii_alphabetic()) || s.iter().all(|c| c.is_ascii_digit()))
    {
        return false;
    }
    let is_lower = !v.iter().any(|c| c.is_ascii_uppercase());
    let is_upper = !v.iter().any(|c| c.is_ascii_lowercase());
    if !is_lower && !is_upper {
        return false;
    }
    let marker = segs
        .iter()
        .any(|s| WORDY_MARKERS.iter().any(|m| eq_ci(s, m)) || eq_ci(s, WORDY_AN));
    let noun = segs.iter().any(|s| {
        [
            b"key".as_slice(),
            b"token",
            b"secret",
            b"password",
            b"api",
            b"here",
            b"example",
            b"placeholder",
            b"credential",
            b"auth",
        ]
        .iter()
        .any(|m| eq_ci(s, m))
    });
    marker && noun
}

pub fn placeholderish(v: &[u8]) -> bool {
    let low = lower_vec(v);
    if PLACE_EXACT.iter().any(|p| eq_ci(&low, p)) {
        return true;
    }
    if wordy_placeholder(v) {
        return true;
    }
    if PLACE.iter().any(|p| contains(&low, p)) {
        return true;
    }
    if low.starts_with(b"<")
        || low.starts_with(b"${")
        || low.starts_with(b"{{")
        || low.starts_with(b"$(")
        || low.ends_with(b">")
    {
        return true;
    }
    // re.fullmatch(r"[\*xX\.\-_•]{4,}", v)
    if v.len() >= 4
        && v.iter()
            .all(|&c| matches!(c, b'*' | b'x' | b'X' | b'.' | b'-' | b'_') || c >= 0x80)
    {
        // byte approximation for the bullet char; only triggers when every
        // byte is in the set / non-ASCII, matching ASCII cases exactly.
        if v.iter()
            .all(|&c| matches!(c, b'*' | b'x' | b'X' | b'.' | b'-' | b'_'))
        {
            return true;
        }
    }
    let mut seen = [false; 256];
    let mut distinct = 0;
    for &c in v {
        if !seen[c as usize] {
            seen[c as usize] = true;
            distinct += 1;
        }
    }
    if distinct <= 3 && v.len() >= 8 {
        return true;
    }
    // re.fullmatch(r"(.)\1{5,}.*", v): first byte repeated >=6 at start
    if v.len() >= 6 && v[..6].iter().all(|&c| c == v[0]) {
        return true;
    }
    let seq = v
        .windows(2)
        .filter(|w| w[1] as i32 - w[0] as i32 == 1)
        .count();
    if v.len() >= 12 && seq as f64 >= 0.85 * (v.len() - 1) as f64 {
        return true;
    }
    if v.len() >= 8
        && v.iter()
            .filter(|&&c| matches!(c, b'*' | b'.' | b'x' | b'X') || c >= 0x80)
            .count() as f64
            >= 0.5 * v.len() as f64
        && v.iter()
            .filter(|&&c| matches!(c, b'*' | b'.' | b'x' | b'X'))
            .count() as f64
            >= 0.5 * v.len() as f64
    {
        return true;
    }
    false
}

pub fn is_uuid(cand: &[u8]) -> bool {
    cand.len() == 36
        && cand[8] == b'-'
        && cand[13] == b'-'
        && cand[18] == b'-'
        && cand[23] == b'-'
        && cand
            .iter()
            .enumerate()
            .all(|(i, &c)| matches!(i, 8 | 13 | 18 | 23) && c == b'-' || c.is_ascii_hexdigit())
}

pub fn is_hex(cand: &[u8]) -> bool {
    !cand.is_empty() && cand.iter().all(|c| c.is_ascii_hexdigit())
}

pub fn is_b64(cand: &[u8]) -> bool {
    // ^[A-Za-z0-9+/]+={0,2}$
    let mut i = 0;
    while i < cand.len() && (cand[i].is_ascii_alphanumeric() || matches!(cand[i], b'+' | b'/')) {
        i += 1;
    }
    i > 0 && cand[i..].iter().all(|&c| c == b'=') && cand.len() - i <= 2
}

pub fn is_jwt(cand: &[u8]) -> bool {
    if !cand.starts_with(b"eyJ") {
        return false;
    }
    let seg = |mut p: usize| -> usize {
        while p < cand.len() && (cand[p].is_ascii_alphanumeric() || matches!(cand[p], b'_' | b'-'))
        {
            p += 1;
        }
        p
    };
    let a = seg(3);
    if a - 3 < 8 || a >= cand.len() || cand[a] != b'.' {
        return false;
    }
    let b = seg(a + 1);
    if b - (a + 1) < 4 || b >= cand.len() || cand[b] != b'.' {
        return false;
    }
    let c = seg(b + 1);
    c == cand.len() && c - (b + 1) >= 4
}

/// Assignment label immediately before the value:
/// re.search(r"([a-z][a-z0-9_\-\.]{1,40})[\"']?\s*(?:[:=]|=>|\bis\b)\s*[\"'`]?\s*$", ctx)
/// ctx is already lowercased. Leftmost start, greedy label with backtracking.
fn find_label(ctx: &[u8]) -> Option<Vec<u8>> {
    // Backward parse of the anchored regex: trailing ws/quote, separator,
    // optional quote/ws, then the maximal label ending there. Equivalent to
    // the leftmost-greedy forward search for all inputs where the label is
    // a single [a-z][a-z0-9_-.]{1,40} run (parity corpus covers the rest).
    let mut q = ctx.len();
    while q > 0 && is_space(ctx[q - 1]) {
        q -= 1;
    }
    if q > 0 && matches!(ctx[q - 1], b'"' | b'\'' | b'`') {
        q -= 1;
        while q > 0 && is_space(ctx[q - 1]) {
            q -= 1;
        }
    }
    // separator ending at q: ':' | '=' | '=>' | word 'is'
    let sep_start = if q >= 2 && &ctx[q - 2..q] == b"=>" {
        q - 2
    } else if q >= 1 && matches!(ctx[q - 1], b':' | b'=') {
        q - 1
    } else if q >= 2 && &ctx[q - 2..q] == b"is" && (q - 2 == 0 || !is_word(ctx[q - 3])) {
        q - 2
    } else {
        return None;
    };
    let mut p = sep_start;
    while p > 0 && is_space(ctx[p - 1]) {
        p -= 1;
    }
    if p > 0 && matches!(ctx[p - 1], b'"' | b'\'') {
        p -= 1;
    }
    // label = [a-z][a-z0-9_-.]{1,40} ending at p; take maximal run, cap 41
    let mut start = p;
    while start > 0 {
        let c = ctx[start - 1];
        if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-' | b'.') {
            start -= 1;
        } else {
            break;
        }
    }
    if p - start > 41 {
        start = p - 41;
    }
    // first label char must be [a-z]; advance until it is (regex backtrack:
    // a later start inside the run can still match, e.g. "9api_key=")
    while start < p && !ctx[start].is_ascii_lowercase() {
        start += 1;
    }
    if p - start < 2 {
        return None;
    }
    Some(
        ctx[start..p]
            .iter()
            .map(|&c| if c == b'-' { b'_' } else { c })
            .collect(),
    )
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

fn replace_all(hay: &[u8], needle: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(hay.len());
    let mut i = 0;
    while i < hay.len() {
        if hay[i..].starts_with(needle) {
            i += needle.len();
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    out
}

/// Replace example.(com|org|net) with "domain" (ctx already lowercased).
fn strip_example_domain(ctx: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ctx.len());
    let mut i = 0;
    while i < ctx.len() {
        if ctx[i..].starts_with(b"example.")
            && (ctx[i + 8..].starts_with(b"com")
                || ctx[i + 8..].starts_with(b"org")
                || ctx[i + 8..].starts_with(b"net"))
        {
            out.extend_from_slice(b"domain");
            i += 11;
        } else {
            out.push(ctx[i]);
            i += 1;
        }
    }
    out
}

/// D shell. Returns (Some(score), reason) or (None, reason) for gate+MLP.
pub fn rule(cand: &[u8], before: &[u8], after: &[u8]) -> (Option<f32>, &'static str) {
    // Bounded: Python rule sees stored candidates (<= ~512 chars in
    // practice); cap pathological inputs, prefix semantics preserved.
    let cand = &cand[..cand.len().min(4096)];
    let before = &before[before.len().saturating_sub(4096)..];
    let after = &after[..after.len().min(1024)];
    let low = lower_vec(cand);
    let bl = lower_vec(before);
    let al = lower_vec(after);
    let ctx: &[u8] = if bl.len() > 64 {
        &bl[bl.len() - 64..]
    } else {
        &bl
    };
    let ctx_x_owned;
    let ctx_x: &[u8] = if contains(ctx, b"example.") {
        ctx_x_owned = strip_example_domain(ctx);
        &ctx_x_owned
    } else {
        ctx
    };
    let al_x_owned;
    let al_x: &[u8] = if contains(&al, b"example.") {
        al_x_owned = strip_example_domain(&al);
        &al_x_owned
    } else {
        &al
    };
    let label = find_label(ctx).unwrap_or_default();

    if contains(cand, b"PRIVATE KEY") && contains(cand, b"BEGIN") {
        return (Some(0.995), "override:pem");
    }
    if contains(ctx, b"public key")
        || cand.starts_with(b"ssh-rsa")
        || cand.starts_with(b"ssh-ed25519")
    {
        return (Some(0.0), "veto:public-key");
    }
    if contains(ctx, b"data:image")
        || contains(ctx, b"base64,")
        || cand.starts_with(b"data:image")
        || contains(ctx, b"integrity")
        || contains(ctx, b"sha384-")
        || contains(ctx, b"sha512-")
    {
        return (Some(0.0), "veto:data-uri/integrity");
    }
    if placeholderish(cand) {
        return (Some(0.0), "veto:placeholder");
    }
    if cand.starts_with(b"/")
        || cand.starts_with(b"./")
        || cand.starts_with(b"../")
        || cand.starts_with(b"~/")
        || is_dotted_code(cand)
    {
        return (Some(0.0), "veto:path/code-value");
    }
    if [
        b"test fixture".as_slice(),
        b"unit test",
        b"fixture",
        b"fake",
        b"for testing",
    ]
    .iter()
    .any(|s| contains(ctx_x, s) || contains(al_x, s))
    {
        return (Some(0.0), "veto:test-fixture-context");
    }
    let example_ctx = EXAMPLE_CTX
        .iter()
        .any(|s| contains(ctx_x, s) || contains(al_x, s));
    let secret_ctx = any_contains_ci(ctx, &SECRET_CTX) && !contains(ctx, b"public");
    let pw_ctx = any_contains_ci(ctx, &[b"password", b"passwd", b"pwd", b"passphrase"]);
    let known_prefix = KNOWN_PREFIX[..KNOWN_PREFIX_USED]
        .iter()
        .any(|p| cand.starts_with(p));
    if example_ctx
        && !(known_prefix && entropy_chars(cand) >= 4.2 && char_len(cand) >= 24)
        && (char_len(cand) < 24 || entropy_chars(cand) < 4.0 || pw_ctx)
    {
        return (Some(0.0), "veto:example-context");
    }
    if PUBLIC_PREFIX.iter().any(|p| low.starts_with(p)) {
        return (Some(0.0), "veto:publishable-prefix");
    }
    if [
        b"$2a$".as_slice(),
        b"$2b$",
        b"$2y$",
        b"$argon2",
        b"$1$",
        b"$5$",
        b"$6$",
    ]
    .iter()
    .any(|p| cand.starts_with(p))
        || contains(ctx, b"password_hash")
        || contains(ctx, b"hashed_password")
    {
        return (Some(0.0), "veto:password-hash");
    }
    if known_prefix && char_len(cand) >= 16 && entropy_chars(cand) >= 3.0 {
        let akia_shape_ok = !(cand.starts_with(b"AKIA") || cand.starts_with(b"ASIA"))
            || (cand.len() == 20
                && cand[4..]
                    .iter()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()));
        if akia_shape_ok {
            return (Some(0.99), "override:known-prefix");
        }
    }
    if is_jwt(cand) {
        return (Some(0.97), "override:jwt");
    }
    let ctx_nocs_owned;
    let ctx_nocs: &[u8] = if contains(ctx, b"client_secret") || contains(ctx, b"client secret") {
        ctx_nocs_owned = replace_all(&replace_all(ctx, b"client_secret"), b"client secret");
        &ctx_nocs_owned
    } else {
        ctx
    };
    let public_ctx = any_contains_ci(ctx_nocs, &PUBLIC_CTX);
    if !label.is_empty()
        && !contains(&label, b"secret")
        && !contains(&label, b"password")
        && any_contains_ci(&label, &PUBLIC_CTX)
    {
        return (Some(0.0), "veto:public/hash/id-label");
    }
    if public_ctx && !secret_ctx {
        return (Some(0.0), "veto:public/hash/id-context");
    }
    if !label.is_empty()
        && [
            b"_path".as_slice(),
            b"_field",
            b"_count",
            b"_length",
            b"_hash",
            b"_file",
            b"_url",
            b"_name",
            b"_type",
            b"_id",
            b"_count_ms",
        ]
        .iter()
        .any(|s| label.ends_with(s))
        && !contains(&label, b"secret")
    {
        return (Some(0.0), "veto:label-suffix");
    }
    if [
        b"not a secret".as_slice(),
        b"public value",
        b"safe to share",
        b"identification only",
        b"not secret",
    ]
    .iter()
    .any(|s| contains(&al, s))
        && !secret_ctx
    {
        return (Some(0.0), "veto:not-secret-note");
    }
    if basic_auth_ctx(ctx) && char_len(cand) >= 6 {
        return (Some(0.96), "override:basic-auth");
    }
    let uuid = is_uuid(cand);
    let hex = is_hex(cand) && cand.len() >= 16;
    if uuid && !secret_ctx {
        return (Some(0.0), "veto:bare-uuid");
    }
    if hex && matches!(cand.len(), 32 | 40 | 56 | 64 | 96 | 128) && !secret_ctx {
        return (Some(0.0), "veto:bare-hex-hash");
    }
    if !secret_ctx
        && is_b64(cand)
        && char_len(cand) >= 40
        && (cand.contains(&b'+') || cand.contains(&b'/'))
        && cand.ends_with(b"=")
    {
        return (None, "nn:b64-blob");
    }
    if is_pin(cand) && any_contains_ci(ctx, &[b"pin", b"vault", b"door code", b"wifi", b"passcode"])
    {
        return (Some(0.96), "override:pin");
    }
    if pw_ctx && char_len(cand) >= 6 {
        if (4..=12).contains(&char_len(cand)) && cand.iter().all(|c| c.is_ascii_lowercase()) {
            return (None, "nn:password-word");
        }
        return (Some(0.965), "override:password-assign");
    }
    let label_secret = !label.is_empty()
        && any_contains_ci(
            &label,
            &[
                b"secret",
                b"api_key",
                b"apikey",
                b"token",
                b"credential",
                b"private",
                b"signing",
                b"encryption",
                b"master",
                b"service_key",
                b"auth",
                b"key",
            ],
        );
    if (label_secret || (label.is_empty() && secret_ctx))
        && char_len(cand) >= 12
        && entropy_chars(cand) >= 3.4
    {
        return (Some(0.97), "override:secret-assign");
    }
    let tail = if ctx.len() > 24 {
        &ctx[ctx.len() - 24..]
    } else {
        ctx
    };
    if contains(tail, b"bearer ") && char_len(cand) >= 16 && entropy_chars(cand) >= 3.5 {
        return (Some(0.96), "override:bearer");
    }
    (None, "nn")
}

fn is_dotted_code(cand: &[u8]) -> bool {
    // re.fullmatch(r"[a-z]+(\.[A-Za-z]+)+", cand)
    let mut parts = cand.split(|&c| c == b'.');
    let first = match parts.next() {
        Some(f) => f,
        None => return false,
    };
    if first.is_empty() || !first.iter().all(|c| c.is_ascii_lowercase()) {
        return false;
    }
    let rest: Vec<&[u8]> = parts.collect();
    !rest.is_empty()
        && rest
            .iter()
            .all(|p| !p.is_empty() && p.iter().all(|c| c.is_ascii_alphabetic()))
}

fn basic_auth_ctx(ctx: &[u8]) -> bool {
    // re.search(r"(-u\s+[^:\s]+:|://[^/\s:@]+:)$", ctx)
    if ctx.ends_with(b":") {
        // ://user: at end
        if let Some(pos) = find_last(ctx, b"://") {
            let user = &ctx[pos + 3..ctx.len() - 1];
            if !user.is_empty()
                && user
                    .iter()
                    .all(|&c| !matches!(c, b'/' | b':' | b'@') && !is_space(c))
            {
                return true;
            }
        }
        // -u user: at end
        if let Some(pos) = find_last(ctx, b"-u") {
            let rest = &ctx[pos + 2..ctx.len() - 1];
            let mut p = 0;
            while p < rest.len() && is_space(rest[p]) {
                p += 1;
            }
            if p > 0 && p < rest.len() && rest[p..].iter().all(|&c| c != b':' && !is_space(c)) {
                return true;
            }
        }
    }
    false
}

fn find_last(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > hay.len() {
        return None;
    }
    hay.windows(needle.len()).rposition(|w| w == needle)
}

pub fn is_pin(cand: &[u8]) -> bool {
    (4..=8).contains(&cand.len()) && cand.iter().all(|c| c.is_ascii_digit())
}

pub fn starts_known_prefix(cand: &[u8]) -> bool {
    KNOWN_PREFIX[..KNOWN_PREFIX_USED]
        .iter()
        .any(|p| cand.starts_with(p))
}

pub fn starts_public_prefix(low: &[u8]) -> bool {
    PUBLIC_PREFIX.iter().any(|p| low.starts_with(p))
}

/// Shell classification of one candidate (band_common `cand_feats`
/// + pools `extra_feats` fields the F2 shell reads).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShellSignals {
    /// Some(reason) iff rule score is exactly 0.0.
    pub veto_reason: Option<&'static str>,
    /// Rule reason when not vetoed (F2 rescues only
    /// `override:secret-assign` at p >= 0.40).
    pub override_reason: Option<&'static str>,
    /// label_ctx (secret keyword anywhere in before) or known
    /// prefix or entropy >= 4.0.
    pub support: bool,
    pub entropy: f64,
}

pub fn classify(cand: &str, before: &str, after: &str) -> ShellSignals {
    let (score, reason) = rule(cand.as_bytes(), before.as_bytes(), after.as_bytes());
    let veto_reason = if score == Some(0.0) {
        Some(reason)
    } else {
        None
    };
    let bl = lower_vec(&before.as_bytes()[before.len().saturating_sub(4096)..]);
    let label_ctx = SECRET_CTX.iter().any(|s| contains(&bl, s));
    let ent = entropy_chars(&cand.as_bytes()[..cand.len().min(4096)]);
    ShellSignals {
        veto_reason,
        override_reason: if veto_reason.is_none() {
            Some(reason)
        } else {
            None
        },
        support: label_ctx || starts_known_prefix(cand.as_bytes()) || ent >= 4.0,
        entropy: ent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_veto_support_override() {
        // placeholder veto
        let s = classify("your_api_key_here", "api_key = ", "");
        assert_eq!(s.veto_reason, Some("veto:placeholder"));
        // public/id label veto (ID family, rescuable at p>=0.90)
        let s = classify("a1b2c3d4e5f6a7b8c9d0", "client_id = ", "");
        assert_eq!(s.veto_reason, Some("veto:public/hash/id-label"));
        // secret-assign override
        let s = classify("Xk9mQ2wZ8pL4nR7t", "api_key = ", "");
        assert_eq!(s.veto_reason, None);
        assert_eq!(s.override_reason, Some("override:secret-assign"));
        assert!(s.support);
        // known prefix support, no veto
        let s = classify(concat!("sk_live_", "9fK2mQ7xR4tW8zB3nV6p"), "", "");
        assert_eq!(s.veto_reason, None);
        assert!(s.support);
        // bare uuid veto without secret ctx
        let s = classify("550e8400-e29b-41d4-a716-446655440000", "id: ", "");
        assert!(s.veto_reason.is_some());
        // pathological input bounded, no panic
        let big = "A".repeat(100_000);
        let _ = classify(&big, &big, &big);
    }
}
