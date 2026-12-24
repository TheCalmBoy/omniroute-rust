//! Int8 pair inference + F2 decision shell for the secret detector.
//!
//! Unwired (S1b): nothing in the request path calls this yet. Port of
//! `secret-nn-swarm/otter-rust2/src/lib.rs` (feature extraction,
//! int8 blob validation, forward pass, F2 shell), narrowed to the
//! shipped pair: dim96 (cand 12288 / ctx 6144 / dim 96 / hid 256) +
//! numx3 (20480 / 8192 / 64 / 192, numeric x3 folded into the MLP
//! numeric rows at pack time, so inference needs no num_scale).
//! `Dims` stays generic; both members score the same candidate and
//! the pair probability is the mean of the two member probabilities.
//! See `weights/PROVENANCE.md` for blob origin and hashes.
//!
//! Safety contract: no `unsafe`, no new dependencies (sha2 was
//! already in the tree), bounded work (candidate/context windows,
//! candidate cap, optional deadline), and fail-open everywhere: a
//! corrupt blob, a non-finite member probability, or an expired
//! deadline yields no probability / no acceptance, never a reject.
//! Candidate strings are secret-shaped: never log them.

use sha2::{Digest, Sha256};
use std::sync::OnceLock;
use std::time::Instant;

/// Hard cap on candidates scored per batch call.
pub const MAX_CANDIDATES: usize = 64;
/// F2 band threshold, pinned by the evaluated shell.
pub const F2_THRESHOLD: f32 = 0.50;

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

/// f16 -> f32 (IEEE 754 half, incl. subnormals/inf/NaN passthrough;
/// finiteness is checked by the caller).
fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) & 1) as u32;
    let exp = ((h >> 10) & 0x1f) as i32;
    let frac = (h & 0x3ff) as u32;
    let bits = if exp == 0 {
        if frac == 0 {
            sign << 31
        } else {
            let mut e = -14i32;
            let mut f = frac;
            while f & 0x400 == 0 {
                f <<= 1;
                e -= 1;
            }
            f &= 0x3ff;
            (sign << 31) | (((e + 127) as u32) << 23) | (f << 13)
        }
    } else if exp == 31 {
        (sign << 31) | (0xff << 23) | (frac << 13)
    } else {
        (sign << 31) | (((exp - 15 + 127) as u32) << 23) | (frac << 13)
    };
    f32::from_bits(bits)
}

pub const NUM: usize = 36;
/// Scored candidate cap (chars). Eval sets max out at 559 chars, so
/// this never binds there; it bounds pathological tokens. The trainer
/// scored the full candidate string in `numeric()` (bag features
/// already truncated to 128 chars), so >1024-char candidates are a
/// documented deviation.
pub const MAX_SCORED_CAND_CHARS: usize = 1024;
pub const CONTEXT_BEFORE_CHARS: usize = 64;
pub const CONTEXT_AFTER_CHARS: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dims {
    pub cand_buckets: usize,
    pub ctx_buckets: usize,
    pub dim: usize,
    pub hid: usize,
}
impl Dims {
    pub fn inp(&self) -> usize {
        self.dim * 2 + NUM
    }
    pub fn nparams(&self) -> usize {
        self.cand_buckets * self.dim
            + self.ctx_buckets * self.dim
            + self.inp() * self.hid
            + self.hid
            + self.hid
            + 1
    }
    fn sane(&self) -> bool {
        (256..=65_536).contains(&self.cand_buckets)
            && (256..=32_768).contains(&self.ctx_buckets)
            && (8..=128).contains(&self.dim)
            && (16..=512).contains(&self.hid)
    }
}

// ---------------------------------------------------------------------
// Feature extraction: verbatim port of otter/otter/src/main.rs
// (cand_ids / words / ctx_ids / numeric), so Rust matches the candle
// trainer exactly, including byte-window n-grams over UTF-8.
// ---------------------------------------------------------------------

fn fnv(parts: &[&[u8]], buckets: usize) -> u32 {
    let mut h: u64 = 0xcbf29ce484222325;
    for p in parts {
        for &b in *p {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    (h % buckets as u64) as u32
}

pub fn cand_ids(cand: &str, buckets: usize, out: &mut Vec<u32>) {
    out.clear();
    // low = first 128 chars, lowercased (trainer verbatim; ASCII fast
    // path is identical because ASCII lowercase is per-byte)
    let head_end = cand
        .char_indices()
        .nth(128)
        .map(|(i, _)| i)
        .unwrap_or(cand.len());
    let head = &cand[..head_end];
    let low: String = if head.is_ascii() {
        head.to_ascii_lowercase()
    } else {
        head.to_lowercase()
    };
    let mut s: Vec<u8> = Vec::with_capacity(low.len() + 2);
    s.push(b'^');
    s.extend_from_slice(low.as_bytes());
    s.push(b'$');
    for n in [3usize, 4, 5] {
        if s.len() < n {
            continue;
        }
        for w in s.windows(n) {
            out.push(fnv(&[&[n as u8], w], buckets));
        }
    }
    let mut shape: Vec<u8> = Vec::with_capacity(head.len());
    for c in head.chars() {
        let m = if c.is_uppercase() {
            'A'
        } else if c.is_lowercase() {
            'a'
        } else if c.is_ascii_digit() {
            '9'
        } else {
            c
        };
        let mut buf = [0u8; 4];
        shape.extend_from_slice(m.encode_utf8(&mut buf).as_bytes());
    }
    if shape.len() >= 4 {
        for w in shape.windows(4) {
            out.push(fnv(&[b"SH", w], buckets));
        }
    }
    for seg in low.split(|c| "_-.+/~=".contains(c)) {
        if !seg.is_empty() {
            out.push(fnv(&[b"SEG", seg.as_bytes()], buckets));
        }
    }
    let pre_end = low
        .char_indices()
        .nth(6)
        .map(|(i, _)| i)
        .unwrap_or(low.len());
    out.push(fnv(&[b"PRE", low[..pre_end].as_bytes()], buckets));
    let len_bucket = cand.len().min(80) / 4;
    let len_s = len_bucket.to_string();
    out.push(fnv(&[b"LEN", len_s.as_bytes()], buckets));
    if out.is_empty() {
        out.push(0);
    }
}

/// Camel-split + lowercase `s` into `buf`, return token slices of buf.
/// Trainer: insert space before uppercase-after-lower/digit, lowercase
/// whole string, split on non-alphanumeric. ASCII fast path identical.
fn word_tokens<'a>(s: &str, buf: &'a mut String) -> Vec<&'a str> {
    buf.clear();
    if s.is_ascii() {
        let mut prev_lower = false;
        for &b in s.as_bytes() {
            if b.is_ascii_uppercase() && prev_lower {
                buf.push(' ');
            }
            prev_lower = b.is_ascii_lowercase() || b.is_ascii_digit();
            buf.push(b.to_ascii_lowercase() as char);
        }
    } else {
        let mut spaced = String::with_capacity(s.len() + 8);
        let mut prev_lower = false;
        for c in s.chars() {
            if c.is_uppercase() && prev_lower {
                spaced.push(' ');
            }
            prev_lower = c.is_lowercase() || c.is_ascii_digit();
            spaced.push(c);
        }
        *buf = spaced.to_lowercase();
    }
    buf.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect()
}

pub fn ctx_ids(before: &str, after: &str, buckets: usize, out: &mut Vec<u32>) {
    out.clear();
    let mut buf = String::new();
    let toks = word_tokens(before, &mut buf);
    let toks = &toks[toks.len().saturating_sub(10)..];
    for t in toks {
        out.push(fnv(&[b"W", t.as_bytes()], buckets));
    }
    for w in toks.windows(2) {
        out.push(fnv(
            &[b"B", w[0].as_bytes(), b"_", w[1].as_bytes()],
            buckets,
        ));
    }
    for t in &toks[toks.len().saturating_sub(3)..] {
        // byte windows of ^t$ without allocating the wrapped string
        let tb = t.as_bytes();
        for n in [3usize, 4] {
            if tb.len() + 2 < n {
                continue;
            }
            for start in 0..=(tb.len() + 2 - n) {
                let mut w = [0u8; 4];
                for k in 0..n {
                    let pos = start + k;
                    w[k] = if pos == 0 {
                        b'^'
                    } else if pos == tb.len() + 1 {
                        b'$'
                    } else {
                        tb[pos - 1]
                    };
                }
                out.push(fnv(&[&[n as u8], &w[..n]], buckets));
            }
        }
    }
    let mut buf2 = String::new();
    for t in word_tokens(after, &mut buf2).iter().take(4) {
        out.push(fnv(&[b"A", t.as_bytes()], buckets));
    }
    if out.is_empty() {
        out.push(0);
    }
}

const KNOWN_PREFIX: &[&str] = &[
    "sk-ant-",
    "sk-or-v1-",
    "sk-proj-",
    "sk_live_",
    "sk_test_",
    "sk-",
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
    "SG.",
    "sq0atp-",
    "sq0csp-",
    "shpat_",
    "lin_api_",
    "sbp_",
];
const PUBLIC_PREFIX: &[&str] = &[
    "pk_live_", "pk_test_", "pk-", "pk_", "pub_", "public_", "client_", "app_", "site_", "anon_",
];
const PLACE: &[&str] = &[
    "example",
    "placeholder",
    "changeme",
    "redacted",
    "your_",
    "your-",
    "insert",
    "replace_me",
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
    "lorem",
    "foobar",
    "hunter2",
    "demo_key",
    "masked",
    "****",
    "vault:",
    "op://",
];
const SECRET_CTX: &[&str] = &[
    "secret",
    "password",
    "passwd",
    "pwd",
    "passphrase",
    "api_key",
    "apikey",
    "api key",
    "access_token",
    "auth_token",
    "refresh_token",
    "private",
    "credential",
    "signing",
    "encryption",
    "master_key",
    "bearer",
    "client_secret",
    "api-key",
    "x-api-key",
];
const PUBLIC_CTX: &[&str] = &[
    "client_id",
    "clientid",
    "app_id",
    "user_id",
    "account_id",
    "public",
    "publishable",
    "site_key",
    "anon_key",
    "hash",
    "sha256",
    "sha1",
    "sha512",
    "md5",
    "checksum",
    "etag",
    "fingerprint",
    "digest",
    "uuid",
    "request_id",
    "trace_id",
    "session_id",
    "order_id",
    "commit",
    "project_id",
    "tenant_id",
    "public_key",
];

/// 36 structural features, trainer verbatim. One deliberate difference:
/// entropy is summed in sorted-char order (trainer used HashMap
/// iteration order); the f32 difference is ~1e-7 relative.
pub fn numeric(cand: &str, before: &str, after: &str) -> [f32; NUM] {
    let nchars = cand.chars().count();
    let n = nchars.max(1) as f32;
    // String-search features. ASCII fast path (case-insensitive byte
    // search, no allocation) is identical to lowercasing first when
    // all inputs are ASCII; otherwise trainer-verbatim lowercasing.
    let ascii = cand.is_ascii() && before.is_ascii() && after.is_ascii();
    let contains_ci = |hay: &str, needle: &str| {
        hay.as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
    };
    let (
        cand_eq_low,
        cand_eq_up,
        place,
        starts_public,
        secret_ctx,
        public_ctx,
        bearer,
        example_ctx,
    ) = if ascii {
        (
            !cand.bytes().any(|b| b.is_ascii_uppercase()),
            !cand.bytes().any(|b| b.is_ascii_lowercase()),
            PLACE.iter().any(|p| contains_ci(cand, p)),
            PUBLIC_PREFIX
                .iter()
                .any(|p| cand.len() >= p.len() && cand[..p.len()].eq_ignore_ascii_case(p)),
            SECRET_CTX.iter().any(|p| contains_ci(before, p)),
            PUBLIC_CTX.iter().any(|p| contains_ci(before, p)),
            contains_ci(before, "bearer"),
            [
                "example",
                "sample",
                "demo",
                "documentation",
                "tutorial",
                "mock",
                "fake",
                "dummy",
            ]
            .iter()
            .any(|p| contains_ci(before, p) || contains_ci(after, p)),
        )
    } else {
        let low = cand.to_lowercase();
        let bl = before.to_lowercase();
        let al = after.to_lowercase();
        (
            cand == low,
            cand == cand.to_uppercase(),
            PLACE.iter().any(|p| low.contains(p)),
            PUBLIC_PREFIX.iter().any(|p| low.starts_with(p)),
            SECRET_CTX.iter().any(|p| bl.contains(p)),
            PUBLIC_CTX.iter().any(|p| bl.contains(p)),
            bl.contains("bearer"),
            [
                "example",
                "sample",
                "demo",
                "documentation",
                "tutorial",
                "mock",
                "fake",
                "dummy",
            ]
            .iter()
            .any(|p| format!("{bl} {al}").contains(p)),
        )
    };
    // single pass counts (same arithmetic as trainer's per-feature scans)
    let (mut up, mut lo, mut dg, mut sym, mut vow) = (0usize, 0, 0, 0, 0);
    let mut sorted: Vec<char> = Vec::with_capacity(nchars);
    for c in cand.chars() {
        if c.is_uppercase() {
            up += 1;
        }
        if c.is_lowercase() {
            lo += 1;
        }
        if c.is_ascii_digit() {
            dg += 1;
        }
        if !c.is_alphanumeric() {
            sym += 1;
        }
        if "aeiou".contains(c.to_ascii_lowercase()) {
            vow += 1;
        }
        sorted.push(c);
    }
    sorted.sort_unstable();
    let mut distinct = 0usize;
    let mut ent = 0f32;
    {
        let mut i = 0usize;
        while i < sorted.len() {
            let mut j = i + 1;
            while j < sorted.len() && sorted[j] == sorted[i] {
                j += 1;
            }
            distinct += 1;
            let p = (j - i) as f32 / n;
            ent += -p * p.log2();
            i = j;
        }
    }
    let hexonly = cand.chars().all(|c| c.is_ascii_hexdigit()) && !cand.is_empty();
    let uuid = cand.len() == 36
        && cand.chars().enumerate().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        });
    let starts = |list: &[&str]| list.iter().any(|p| cand.starts_with(p)) as u8 as f32;
    [
        (n.min(96.0)) / 96.0,
        n.min(32.0) / 32.0,
        (n < 10.0) as u8 as f32,
        (n < 16.0) as u8 as f32,
        (16.0..=64.0).contains(&n) as u8 as f32,
        (n > 64.0) as u8 as f32,
        ent / 6.0,
        up as f32 / n,
        lo as f32 / n,
        dg as f32 / n,
        sym as f32 / n,
        vow as f32 / n,
        distinct as f32 / n,
        hexonly as u8 as f32,
        uuid as u8 as f32,
        cand_eq_low as u8 as f32,
        cand_eq_up as u8 as f32,
        cand.chars()
            .next()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false) as u8 as f32,
        cand.contains('=') as u8 as f32,
        cand.contains('+') as u8 as f32,
        cand.contains('/') as u8 as f32,
        cand.contains('_') as u8 as f32,
        cand.contains('-') as u8 as f32,
        cand.contains('.') as u8 as f32,
        (cand.matches('.').count().min(4)) as f32 / 4.0,
        cand.ends_with('=') as u8 as f32,
        (distinct <= 4) as u8 as f32,
        (cand.starts_with("eyJ") && cand.matches('.').count() == 2) as u8 as f32,
        ([32usize, 40, 56, 64, 96, 128].contains(&(n as usize)) && hexonly) as u8 as f32,
        place as u8 as f32,
        starts_public as u8 as f32,
        starts(KNOWN_PREFIX),
        secret_ctx as u8 as f32,
        public_ctx as u8 as f32,
        bearer as u8 as f32,
        example_ctx as u8 as f32,
    ]
}

/// Enforce the trained windows: candidate first 1024 chars, before
/// last 64 chars, after first 40 chars. Identity on extractor output
/// (eval sets: cand <= 559 chars, before <= 64, after <= 40).
fn window<'a>(cand: &'a str, before: &'a str, after: &'a str) -> (&'a str, &'a str, &'a str) {
    let cand = match cand.char_indices().nth(MAX_SCORED_CAND_CHARS) {
        Some((i, _)) => &cand[..i],
        None => cand,
    };
    let bcount = before.chars().count();
    let before = if bcount > CONTEXT_BEFORE_CHARS {
        let i = before
            .char_indices()
            .nth(bcount - CONTEXT_BEFORE_CHARS)
            .map(|(i, _)| i)
            .unwrap_or(0);
        &before[i..]
    } else {
        before
    };
    let after = match after.char_indices().nth(CONTEXT_AFTER_CHARS) {
        Some((i, _)) => &after[..i],
        None => after,
    };
    (cand, before, after)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbScale {
    /// Per-row symmetric scale stored f16 (trainer quantize-eval scheme).
    PerRow,
    /// One f32 scale per table; i32 bag accumulation.
    PerTensor,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MlpMode {
    /// MLP kept f32 (trainer quantize-eval scheme).
    F32,
    /// w1 int8 per-output-channel, w2 int8 per-tensor, biases f32.
    Int8,
}

/// Int8 blob format, 96-byte little-endian header:
/// magic `OTTER\0\x02\0` | version u32=1 | header_len u32=96 |
/// arch u32=1 | feature_spec u32=1 | cand_buckets u32 | ctx_buckets u32 |
/// dim u32 | hid u32 | num u32=36 | emb_scale u32 (0 per-row, 1 per-tensor) |
/// mlp_mode u32 (0 f32, 1 int8) | threshold f32 | payload_len u64 |
/// sha256(payload) 32 B.
/// Payload: emb_c i8[cand*dim], emb_c scales (f16[cand] | f32),
/// emb_x i8[ctx*dim], emb_x scales,
/// then mlp f32: w1 f32[inp*hid], b1 f32[hid], w2 f32[hid], b2 f32;
/// or mlp int8: w1 i8[inp*hid], w1 scales f32[hid], b1 f32[hid],
/// w2 i8[hid], w2 scale f32, b2 f32. w1 layout [inp][hid] as trained.
pub const HEADER_LEN: usize = 96;
const MAGIC: &[u8; 8] = b"OTTER\0\x02\0";
/// Hard cap: largest sane payload (65536+32768)*128 emb + scales + MLP
/// is ~13 MB; reject anything above 16 MiB before allocating/checking.
pub const MAX_BLOB_BYTES: usize = 16 * 1024 * 1024;

fn payload_len(dims: Dims, emb: EmbScale, mlp: MlpMode) -> usize {
    let scales = |rows: usize| match emb {
        EmbScale::PerRow => rows * 2,
        EmbScale::PerTensor => 4,
    };
    let mut n = dims.cand_buckets * dims.dim
        + scales(dims.cand_buckets)
        + dims.ctx_buckets * dims.dim
        + scales(dims.ctx_buckets);
    n += match mlp {
        MlpMode::F32 => (dims.inp() * dims.hid + dims.hid + dims.hid + 1) * 4,
        MlpMode::Int8 => dims.inp() * dims.hid + dims.hid * 4 + dims.hid * 4 + dims.hid + 4 + 4,
    };
    n
}

pub struct Int8Model<'a> {
    pub dims: Dims,
    pub emb_scale: EmbScale,
    pub mlp_mode: MlpMode,
    pub threshold: f32,
    payload: &'a [u8],
    // offsets into payload
    emb_c_off: usize,
    emb_c_scale_off: usize,
    emb_x_off: usize,
    emb_x_scale_off: usize,
    mlp_off: usize,
}

fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}
fn rd_f32(b: &[u8], off: usize) -> f32 {
    f32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

impl<'a> Int8Model<'a> {
    /// Validate header, dims caps, exact payload length, sha256, and
    /// finiteness of every scale/bias (and of the whole MLP in f32
    /// mode). Any failure -> None -> caller fails open.
    pub fn from_blob(blob: &'a [u8]) -> Option<Self> {
        if blob.len() < HEADER_LEN || blob.len() > MAX_BLOB_BYTES {
            return None;
        }
        if &blob[0..8] != MAGIC
            || rd_u32(blob, 8) != 1
            || rd_u32(blob, 12) as usize != HEADER_LEN
            || rd_u32(blob, 16) != 1
            || rd_u32(blob, 20) != 1
            || rd_u32(blob, 40) as usize != NUM
        {
            return None;
        }
        let dims = Dims {
            cand_buckets: rd_u32(blob, 24) as usize,
            ctx_buckets: rd_u32(blob, 28) as usize,
            dim: rd_u32(blob, 32) as usize,
            hid: rd_u32(blob, 36) as usize,
        };
        if !dims.sane() {
            return None;
        }
        let emb_scale = match rd_u32(blob, 44) {
            0 => EmbScale::PerRow,
            1 => EmbScale::PerTensor,
            _ => return None,
        };
        let mlp_mode = match rd_u32(blob, 48) {
            0 => MlpMode::F32,
            1 => MlpMode::Int8,
            _ => return None,
        };
        let threshold = rd_f32(blob, 52);
        if !threshold.is_finite() || !(0.0..=1.0).contains(&threshold) {
            return None;
        }
        let plen = u64::from_le_bytes(blob[56..64].try_into().ok()?) as usize;
        if plen != payload_len(dims, emb_scale, mlp_mode) || blob.len() != HEADER_LEN + plen {
            return None;
        }
        let payload = &blob[HEADER_LEN..];
        if sha256(payload)[..] != blob[64..96] {
            return None;
        }
        let scale_bytes = |rows: usize| match emb_scale {
            EmbScale::PerRow => rows * 2,
            EmbScale::PerTensor => 4,
        };
        let emb_c_off = 0;
        let emb_c_scale_off = dims.cand_buckets * dims.dim;
        let emb_x_off = emb_c_scale_off + scale_bytes(dims.cand_buckets);
        let emb_x_scale_off = emb_x_off + dims.ctx_buckets * dims.dim;
        let mlp_off = emb_x_scale_off + scale_bytes(dims.ctx_buckets);
        let m = Self {
            dims,
            emb_scale,
            mlp_mode,
            threshold,
            payload,
            emb_c_off,
            emb_c_scale_off,
            emb_x_off,
            emb_x_scale_off,
            mlp_off,
        };
        // finiteness: scales >= 0 finite; biases/scales finite; f32 MLP all finite
        for (off, rows) in [
            (m.emb_c_scale_off, dims.cand_buckets),
            (m.emb_x_scale_off, dims.ctx_buckets),
        ] {
            match emb_scale {
                EmbScale::PerRow => {
                    for r in 0..rows {
                        let s = m.row_scale(off, r);
                        if !s.is_finite() || s < 0.0 {
                            return None;
                        }
                    }
                }
                EmbScale::PerTensor => {
                    let s = rd_f32(payload, off);
                    if !s.is_finite() || s < 0.0 {
                        return None;
                    }
                }
            }
        }
        match mlp_mode {
            MlpMode::F32 => {
                let mut i = m.mlp_off;
                while i < payload.len() {
                    if !rd_f32(payload, i).is_finite() {
                        return None;
                    }
                    i += 4;
                }
            }
            MlpMode::Int8 => {
                let w1s = m.mlp_off + dims.inp() * dims.hid;
                for j in 0..dims.hid {
                    let s = rd_f32(payload, w1s + j * 4);
                    if !s.is_finite() || s < 0.0 {
                        return None;
                    }
                }
                let b1 = w1s + dims.hid * 4;
                for j in 0..dims.hid {
                    if !rd_f32(payload, b1 + j * 4).is_finite() {
                        return None;
                    }
                }
                let tail = b1 + dims.hid * 4 + dims.hid;
                let s2 = rd_f32(payload, tail);
                if !s2.is_finite() || s2 < 0.0 || !rd_f32(payload, tail + 4).is_finite() {
                    return None;
                }
            }
        }
        Some(m)
    }
    fn row_scale(&self, scale_off: usize, row: usize) -> f32 {
        let h = u16::from_le_bytes(
            self.payload[scale_off + row * 2..scale_off + row * 2 + 2]
                .try_into()
                .unwrap(),
        );
        f16_to_f32(h)
    }
    pub fn payload_bytes(&self) -> usize {
        self.payload.len()
    }
}

/// Reusable per-call scratch: no heap allocation after warmup at a
/// given dims size.
#[derive(Default)]
pub struct Scratch {
    ids: Vec<u32>,
    x: Vec<f32>,
    h: Vec<f32>,
    acc: Vec<i32>,
    runs: Vec<(u32, u32)>,
}

impl Int8Model<'_> {
    pub fn score_candidate(&self, cand: &str, before: &str, after: &str) -> f32 {
        sigmoid(self.logit_candidate(cand, before, after, &mut Scratch::default()))
    }
    pub fn logit_candidate(&self, cand: &str, before: &str, after: &str, sc: &mut Scratch) -> f32 {
        let (cand, before, after) = window(cand, before, after);
        let d = self.dims;
        sc.x.clear();
        sc.x.resize(d.inp(), 0.0);
        // candidate bag
        cand_ids(cand, d.cand_buckets, &mut sc.ids);
        self.bag(true, sc);
        // context bag
        ctx_ids(before, after, d.ctx_buckets, &mut sc.ids);
        self.bag(false, sc);
        let num = numeric(cand, before, after);
        sc.x[d.dim * 2..].copy_from_slice(&num);
        self.mlp(sc)
    }
    fn bag(&self, is_cand: bool, sc: &mut Scratch) {
        let d = self.dims;
        let dst = if is_cand { 0 } else { d.dim };
        let count = sc.ids.len() as f32;
        // (id, multiplicity) stream, optionally deduped
        sc.runs.clear();
        if sc.ids.len() > 24 {
            sc.ids.sort_unstable();
            for &id in &sc.ids {
                match sc.runs.last_mut() {
                    Some((last, n)) if *last == id => *n += 1,
                    _ => sc.runs.push((id, 1)),
                }
            }
        } else {
            sc.runs.extend(sc.ids.iter().map(|&id| (id, 1)));
        }
        let runs = std::mem::take(&mut sc.runs);
        {
            let m = self;
            {
                let (off, scale_off) = if is_cand {
                    (m.emb_c_off, m.emb_c_scale_off)
                } else {
                    (m.emb_x_off, m.emb_x_scale_off)
                };
                match m.emb_scale {
                    EmbScale::PerRow => {
                        for &(id, mult) in &runs {
                            let coeff = m.row_scale(scale_off, id as usize) * mult as f32 / count;
                            let row = &m.payload
                                [off + id as usize * d.dim..off + (id as usize + 1) * d.dim];
                            for (xd, &q) in sc.x[dst..dst + d.dim].iter_mut().zip(row) {
                                *xd += coeff * q as i8 as f32;
                            }
                        }
                    }
                    EmbScale::PerTensor => {
                        sc.acc.clear();
                        sc.acc.resize(d.dim, 0);
                        for &(id, mult) in &runs {
                            let row = &m.payload
                                [off + id as usize * d.dim..off + (id as usize + 1) * d.dim];
                            for (a, &q) in sc.acc.iter_mut().zip(row) {
                                *a += q as i8 as i32 * mult as i32;
                            }
                        }
                        let coeff = rd_f32(m.payload, scale_off) / count;
                        for (xd, &a) in sc.x[dst..dst + d.dim].iter_mut().zip(&sc.acc) {
                            *xd = a as f32 * coeff;
                        }
                    }
                }
            }
        }
        sc.runs = runs;
    }
    fn mlp(&self, sc: &mut Scratch) -> f32 {
        let d = self.dims;
        sc.h.clear();
        sc.h.resize(d.hid, 0.0);
        {
            let m = self;
            match m.mlp_mode {
                MlpMode::F32 => {
                    let w1_off = m.mlp_off;
                    let b1_off = w1_off + d.inp() * d.hid * 4;
                    let w2_off = b1_off + d.hid * 4;
                    for j in 0..d.hid {
                        sc.h[j] = rd_f32(m.payload, b1_off + j * 4);
                    }
                    for i in 0..d.inp() {
                        let xi = sc.x[i];
                        if xi == 0.0 {
                            continue;
                        }
                        let base = w1_off + i * d.hid * 4;
                        for j in 0..d.hid {
                            sc.h[j] += xi * rd_f32(m.payload, base + j * 4);
                        }
                    }
                    let mut logit = rd_f32(m.payload, w2_off + d.hid * 4);
                    for j in 0..d.hid {
                        if sc.h[j] > 0.0 {
                            logit += sc.h[j] * rd_f32(m.payload, w2_off + j * 4);
                        }
                    }
                    logit
                }
                MlpMode::Int8 => {
                    let w1_off = m.mlp_off;
                    let w1s_off = w1_off + d.inp() * d.hid;
                    let b1_off = w1s_off + d.hid * 4;
                    let w2_off = b1_off + d.hid * 4;
                    let s2_off = w2_off + d.hid;
                    for i in 0..d.inp() {
                        let xi = sc.x[i];
                        if xi == 0.0 {
                            continue;
                        }
                        let row = &m.payload[w1_off + i * d.hid..w1_off + (i + 1) * d.hid];
                        for (hj, &q) in sc.h.iter_mut().zip(row) {
                            *hj += xi * q as i8 as f32;
                        }
                    }
                    let s2 = rd_f32(m.payload, s2_off);
                    let mut logit = rd_f32(m.payload, s2_off + 4);
                    for j in 0..d.hid {
                        let hj = rd_f32(m.payload, b1_off + j * 4)
                            + rd_f32(m.payload, w1s_off + j * 4) * sc.h[j];
                        if hj > 0.0 {
                            logit += hj * (m.payload[w2_off + j] as i8 as f32 * s2);
                        }
                    }
                    logit
                }
            }
        }
    }
}

pub fn sigmoid(logit: f32) -> f32 {
    1.0 / (1.0 + (-logit).exp())
}

// ---------------------------------------------------------------------
// Embedded pair + prob-avg scoring, fail-open.
// ---------------------------------------------------------------------

static EMBEDDED_DIM96: &[u8] = include_bytes!("weights/dim96_full_s2-int8.bin");
static EMBEDDED_NUMX3: &[u8] = include_bytes!("weights/numx3_full_s2-int8.bin");

/// Embedded pair (dim96, numx3), each validated (incl. payload
/// sha256) once. `None` if either blob is invalid: the pair is
/// all-or-nothing, never silently a single model. First call hashes
/// ~3.8 MB; callers should warm it off the request path.
pub fn embedded_pair() -> Option<[&'static Int8Model<'static>; 2]> {
    static CELL: OnceLock<Option<[Int8Model<'static>; 2]>> = OnceLock::new();
    let cell = CELL.get_or_init(|| {
        match (
            Int8Model::from_blob(EMBEDDED_DIM96),
            Int8Model::from_blob(EMBEDDED_NUMX3),
        ) {
            (Some(a), Some(b)) => Some([a, b]),
            _ => None,
        }
    });
    cell.as_ref().map(|[a, b]| [a, b])
}

/// Pair probability from explicit members: mean of member probs.
/// `None` (fail open) unless *every* member produced a finite prob
/// in [0, 1] — a single surviving member must not cross a rescue
/// threshold. Empty `models` is the corrupt-blob case: `None`.
pub fn pair_prob_with(
    models: &[&Int8Model<'_>],
    cand: &str,
    before: &str,
    after: &str,
    sc: &mut Scratch,
) -> Option<f32> {
    if models.is_empty() {
        return None;
    }
    let mut sum = 0f64;
    for m in models {
        let p = sigmoid(m.logit_candidate(cand, before, after, sc));
        if !p.is_finite() || !(0.0..=1.0).contains(&p) {
            return None;
        }
        sum += p as f64;
    }
    let mean = (sum / models.len() as f64) as f32;
    mean.is_finite().then_some(mean)
}

/// Pair probability from the embedded pair. `None` = fail open.
pub fn pair_prob(cand: &str, before: &str, after: &str, sc: &mut Scratch) -> Option<f32> {
    let pair = embedded_pair()?;
    pair_prob_with(&pair, cand, before, after, sc)
}

/// Score a bounded batch: at most [`MAX_CANDIDATES`] entries are
/// scored (extra entries yield `None`), the deadline is checked
/// between candidates, and a corrupt pair yields all `None`
/// (fail-open empty). Result length always equals input length.
pub fn pair_prob_batch(
    cands: &[(&str, &str, &str)],
    deadline: Option<Instant>,
) -> Vec<Option<f32>> {
    let mut out = vec![None; cands.len()];
    let Some(pair) = embedded_pair() else {
        return out;
    };
    let mut sc = Scratch::default();
    for (i, &(cand, before, after)) in cands.iter().enumerate().take(MAX_CANDIDATES) {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            break;
        }
        out[i] = pair_prob_with(&pair, cand, before, after, &mut sc);
    }
    out
}

// ---------------------------------------------------------------------
// F2 shell (threshold pinned 0.50).
// ---------------------------------------------------------------------

/// Hybrid band score at the F2 threshold: veto -> 0; p >= 0.95 as-is;
/// p >= 0.50 only with support; otherwise capped at 0.49. Non-finite
/// p -> 0. Acceptance is decided by [`decide_f2`], not by the band
/// alone (rescues accept below/above the band rules).
pub fn band_score(p: f32, veto: bool, support: bool) -> f32 {
    if veto || !p.is_finite() {
        0.0
    } else if p >= 0.95 || (p >= F2_THRESHOLD && support) {
        p
    } else {
        p.min(F2_THRESHOLD - 0.01)
    }
}

fn id_family(reason: Option<&str>) -> bool {
    matches!(
        reason,
        Some("veto:public/hash/id-label")
            | Some("veto:public/hash/id-context")
            | Some("veto:label-suffix")
    )
}

/// F2 acceptance for one candidate at pair probability `p`.
/// - ID-family veto rescued only at p >= 0.90 (Pedro-approved).
/// - Any other veto: never accepted.
/// - secret-assign override rescued at p >= 0.40.
/// - p >= 0.95 accepted; p >= 0.50 accepted with support or
///   extended support (len >= 32 chars and entropy >= 3.5, or a
///   URL-credential context).
/// Non-finite p / entropy never accepts.
pub fn f2_accept(
    p: f32,
    veto_reason: Option<&str>,
    override_reason: Option<&str>,
    support: bool,
    cand_char_len: usize,
    entropy: f64,
    url_cred: bool,
) -> Option<&'static str> {
    if !p.is_finite() || !entropy.is_finite() {
        return None;
    }
    if id_family(veto_reason) && p >= 0.90 {
        return Some("f2:id-family-rescue");
    }
    if veto_reason.is_some() {
        return None;
    }
    if override_reason == Some("override:secret-assign") && p >= 0.40 {
        return Some("f2:secret-assign-rescue");
    }
    if p >= 0.95 {
        return Some("champion:high");
    }
    if p >= F2_THRESHOLD && (support || (cand_char_len >= 32 && entropy >= 3.5) || url_cred) {
        return Some(if support {
            "champion:mid-support"
        } else {
            "f2:extended-support"
        });
    }
    None
}

/// URL-credential context predicate (candidate is the password in
/// `scheme://user:pass`, or the user in `scheme://user@...`).
pub fn url_cred(before: &str, after: &str) -> bool {
    if let Some(idx) = before.rfind("://") {
        let rest = &before[idx + 3..];
        if !rest.is_empty()
            && !rest
                .chars()
                .any(|c| c == '/' || c.is_whitespace() || c == '@')
            && rest.contains(':')
            && !rest.starts_with(':')
        {
            return true;
        }
        if !rest.is_empty()
            && !rest
                .chars()
                .any(|c| c == '/' || c.is_whitespace() || c == ':' || c == '@')
            && after.starts_with('@')
        {
            return true;
        }
    }
    false
}

/// Shannon entropy over chars, bounded to the scored window.
fn char_entropy(s: &str) -> f64 {
    let mut chars: Vec<char> = s.chars().take(MAX_SCORED_CAND_CHARS).collect();
    if chars.is_empty() {
        return 0.0;
    }
    chars.sort_unstable();
    let n = chars.len() as f64;
    let mut ent = 0f64;
    let mut i = 0usize;
    while i < chars.len() {
        let mut j = i + 1;
        while j < chars.len() && chars[j] == chars[i] {
            j += 1;
        }
        let q = (j - i) as f64 / n;
        ent += -q * q.log2();
        i = j;
    }
    ent
}

/// Rule signals for one candidate, produced by the arms slice (S1c).
/// Reason strings are the evaluated shell's vocabulary.
#[derive(Clone, Copy, Debug, Default)]
pub struct F2Signals<'a> {
    pub veto_reason: Option<&'a str>,
    pub override_reason: Option<&'a str>,
    pub support: bool,
}

/// One candidate's F2 outcome. `p: None` = fail open (corrupt pair,
/// non-finite member, or deadline); never a reject.
#[derive(Clone, Copy, Debug)]
pub struct F2Decision {
    pub p: Option<f32>,
    pub band: f32,
    pub accepted_by: Option<&'static str>,
}

impl F2Decision {
    pub fn accepted(&self) -> bool {
        self.accepted_by.is_some()
    }
    fn fail_open() -> Self {
        Self {
            p: None,
            band: 0.0,
            accepted_by: None,
        }
    }
}

/// F2 decision from an already-computed pair probability.
pub fn decide_f2_at(
    p: Option<f32>,
    cand: &str,
    before: &str,
    after: &str,
    signals: F2Signals<'_>,
) -> F2Decision {
    let Some(p) = p.filter(|p| p.is_finite() && (0.0..=1.0).contains(p)) else {
        return F2Decision::fail_open();
    };
    let cand_len = cand.chars().take(MAX_SCORED_CAND_CHARS + 1).count();
    F2Decision {
        p: Some(p),
        band: band_score(p, signals.veto_reason.is_some(), signals.support),
        accepted_by: f2_accept(
            p,
            signals.veto_reason,
            signals.override_reason,
            signals.support,
            cand_len,
            char_entropy(cand),
            url_cred(before, after),
        ),
    }
}

/// Score one candidate with the embedded pair and apply F2.
/// Vetoed candidates outside the ID family are not scored (band 0,
/// never accepted) — same short-circuit as the evaluated shell.
pub fn decide_f2(
    cand: &str,
    before: &str,
    after: &str,
    signals: F2Signals<'_>,
    sc: &mut Scratch,
) -> F2Decision {
    if signals.veto_reason.is_some() && !id_family(signals.veto_reason) {
        return F2Decision {
            p: None,
            band: 0.0,
            accepted_by: None,
        };
    }
    let p = pair_prob(cand, before, after, sc);
    decide_f2_at(p, cand, before, after, signals)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn embedded_pair_dims_and_scores() {
        let pair = embedded_pair().expect("embedded blobs must validate");
        assert_eq!(
            pair[0].dims,
            Dims {
                cand_buckets: 12288,
                ctx_buckets: 6144,
                dim: 96,
                hid: 256
            }
        );
        assert_eq!(
            pair[1].dims,
            Dims {
                cand_buckets: 20480,
                ctx_buckets: 8192,
                dim: 64,
                hid: 192
            }
        );
        let mut sc = Scratch::default();
        let p = pair_prob(
            "sk_live_EXAMPLEONLYNOTREAL",
            "api_key = ",
            "",
            &mut sc,
        )
        .expect("finite pair prob");
        assert!((0.0..=1.0).contains(&p), "p={p}");
    }

    #[test]
    fn corrupt_blob_fails_open() {
        assert!(Int8Model::from_blob(&[]).is_none());
        assert!(Int8Model::from_blob(&EMBEDDED_DIM96[..100]).is_none());
        let mut bad = EMBEDDED_DIM96.to_vec();
        let last = bad.len() - 1;
        bad[last] ^= 0xff;
        assert!(
            Int8Model::from_blob(&bad).is_none(),
            "payload sha256 must catch flip"
        );
        let mut bad_hdr = EMBEDDED_NUMX3.to_vec();
        bad_hdr[24] = 0xff;
        assert!(Int8Model::from_blob(&bad_hdr).is_none());
        // Empty member list = corrupt pair: no prob, no acceptance.
        let mut sc = Scratch::default();
        assert_eq!(pair_prob_with(&[], "x", "api_key=", "", &mut sc), None);
        let d = decide_f2_at(None, "x", "api_key=", "", F2Signals::default());
        assert!(!d.accepted() && d.p.is_none() && d.band == 0.0);
    }

    #[test]
    fn f2_shell_thresholds() {
        let id = Some("veto:public/hash/id-label");
        assert_eq!(
            f2_accept(0.90, id, None, false, 20, 3.0, false),
            Some("f2:id-family-rescue")
        );
        assert_eq!(f2_accept(0.899, id, None, false, 20, 3.0, false), None);
        assert_eq!(
            f2_accept(0.99, Some("veto:placeholder"), None, true, 40, 5.0, true),
            None
        );
        let sa = Some("override:secret-assign");
        assert_eq!(
            f2_accept(0.40, None, sa, false, 12, 2.0, false),
            Some("f2:secret-assign-rescue")
        );
        assert_eq!(f2_accept(0.399, None, sa, false, 12, 2.0, false), None);
        assert_eq!(
            f2_accept(0.95, None, None, false, 12, 2.0, false),
            Some("champion:high")
        );
        assert_eq!(
            f2_accept(0.50, None, None, true, 12, 2.0, false),
            Some("champion:mid-support")
        );
        assert_eq!(
            f2_accept(0.50, None, None, false, 32, 3.5, false),
            Some("f2:extended-support")
        );
        assert_eq!(f2_accept(0.50, None, None, false, 31, 3.5, false), None);
        assert_eq!(f2_accept(0.50, None, None, false, 32, 3.49, false), None);
        assert_eq!(
            f2_accept(0.50, None, None, false, 12, 2.0, true),
            Some("f2:extended-support")
        );
        assert_eq!(f2_accept(0.499, None, None, true, 40, 5.0, true), None);
        for p in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(f2_accept(p, None, sa, true, 40, 5.0, true), None);
            assert_eq!(band_score(p, false, true), 0.0);
        }
        assert_eq!(
            f2_accept(0.99, None, None, false, 40, f64::NAN, false),
            None
        );
    }

    #[test]
    fn band_at_f2_threshold() {
        assert_eq!(band_score(0.99, true, true), 0.0);
        assert_eq!(band_score(0.95, false, false), 0.95);
        assert_eq!(band_score(0.60, false, true), 0.60);
        assert_eq!(band_score(0.60, false, false), 0.49);
        assert_eq!(band_score(0.30, false, false), 0.30);
    }

    #[test]
    fn batch_bounded_and_deadline_fail_open() {
        let cands: Vec<(&str, &str, &str)> = (0..MAX_CANDIDATES + 5)
            .map(|_| ("abc123", "id = ", ""))
            .collect();
        let out = pair_prob_batch(&cands, None);
        assert_eq!(out.len(), cands.len());
        assert!(out[..MAX_CANDIDATES].iter().all(|p| p.is_some()));
        assert!(out[MAX_CANDIDATES..].iter().all(|p| p.is_none()));
        let expired = pair_prob_batch(&cands[..4], Some(Instant::now() - Duration::from_secs(1)));
        assert!(expired.iter().all(|p| p.is_none()));
    }

    #[test]
    fn decide_f2_veto_short_circuits() {
        let mut sc = Scratch::default();
        let d = decide_f2(
            "whatever",
            "x = ",
            "",
            F2Signals {
                veto_reason: Some("veto:placeholder"),
                ..Default::default()
            },
            &mut sc,
        );
        assert!(!d.accepted() && d.p.is_none());
    }

    // Parity vs Python stored scores. Run explicitly:
    // SECRET_NN_SWARM=~/workspace/projects/secret-nn-swarm \
    // cargo test --release parity_panel_frozen_chaos -- --ignored --nocapture
    #[test]
    #[ignore]
    fn parity_panel_frozen_chaos() {
        let base = std::env::var("SECRET_NN_SWARM").expect("SECRET_NN_SWARM env");
        let pair = embedded_pair().expect("pair");
        let mut sc = Scratch::default();
        for set in ["panel", "frozen", "chaos"] {
            let cand_text =
                std::fs::read_to_string(format!("{base}/otter9-combine/data/{set}_cands.jsonl"))
                    .unwrap();
            let rows: Vec<serde_json::Value> = cand_text
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            let load = |name: &str| -> Vec<Vec<f64>> {
                std::fs::read_to_string(format!("{base}/otter9-combine/{name}_scores.tsv"))
                    .unwrap()
                    .lines()
                    .map(|l| {
                        l.split('\t')
                            .nth(2)
                            .unwrap_or("")
                            .split(',')
                            .filter(|x| !x.is_empty())
                            .map(|x| x.parse().unwrap())
                            .collect()
                    })
                    .collect()
            };
            let int8 = [
                load(&format!("dim96_full_s2_{set}_int8")),
                load(&format!("numx3_full_s2_{set}_int8")),
            ];
            let f32s = ["dim96_full_s2", "numx3_full_s2"].map(|m| {
                let name = format!("{m}_{set}");
                let p = format!("{base}/otter9-combine/{name}_scores.tsv");
                std::path::Path::new(&p).exists().then(|| load(&name))
            });
            let (mut n, mut max_dp, mut sum_dp) = (0usize, 0f64, 0f64);
            let (mut max_f32, mut sum_f32, mut n_f32) = (0f64, 0f64, 0usize);
            let thresholds = [0.10f64, 0.40, 0.50, 0.90, 0.95];
            let mut flips = [0usize; 5];
            let mut flips_f32 = [0usize; 5];
            for (i, row) in rows.iter().enumerate() {
                for (j, c) in row["cands"].as_array().unwrap().iter().enumerate() {
                    let (cand, before, after) = (
                        c[0].as_str().unwrap(),
                        c[1].as_str().unwrap(),
                        c[2].as_str().unwrap(),
                    );
                    let ours: Vec<f64> = pair
                        .iter()
                        .map(|m| sigmoid(m.logit_candidate(cand, before, after, &mut sc)) as f64)
                        .collect();
                    let our_pair = (ours[0] + ours[1]) / 2.0;
                    let stored_pair = (int8[0][i][j] + int8[1][i][j]) / 2.0;
                    let dp = (our_pair - stored_pair).abs();
                    max_dp = max_dp.max(dp);
                    sum_dp += dp;
                    n += 1;
                    for (k, t) in thresholds.iter().enumerate() {
                        if (our_pair >= *t) != (stored_pair >= *t) {
                            flips[k] += 1;
                        }
                    }
                    if let [Some(a), Some(b)] = &f32s {
                        let stored_f32 = (a[i][j] + b[i][j]) / 2.0;
                        let dp = (our_pair - stored_f32).abs();
                        max_f32 = max_f32.max(dp);
                        sum_f32 += dp;
                        n_f32 += 1;
                        for (k, t) in thresholds.iter().enumerate() {
                            if (our_pair >= *t) != (stored_f32 >= *t) {
                                flips_f32[k] += 1;
                            }
                        }
                    }
                }
            }
            println!(
                "PARITY {set} n={n} vs_int8 max|dp|={max_dp:.6} mean={:.6} flips@.10/.40/.50/.90/.95={flips:?}",
                sum_dp / n as f64
            );
            if n_f32 > 0 {
                println!(
                    "PARITY {set} vs_f32 max|dp|={max_f32:.6} mean={:.6} flips={flips_f32:?}",
                    sum_f32 / n_f32 as f64
                );
            }
            // Stored int8 scores quantize embeddings only (MLP f32);
            // the shipped blob also quantizes the MLP, so deltas are
            // the int8 class (~0.02 max on val), not exact.
            assert!(max_dp < 0.03, "{set} int8 parity max|dp|={max_dp}");
        }
    }

    // Perf: per-candidate pair + 64-candidate request, panel cands.
    #[test]
    #[ignore]
    fn perf_pair() {
        let base = std::env::var("SECRET_NN_SWARM").expect("SECRET_NN_SWARM env");
        let text = std::fs::read_to_string(format!("{base}/otter9-combine/data/panel_cands.jsonl"))
            .unwrap();
        let mut cands: Vec<(String, String, String)> = Vec::new();
        for l in text.lines() {
            let row: serde_json::Value = serde_json::from_str(l).unwrap();
            for c in row["cands"].as_array().unwrap() {
                cands.push((
                    c[0].as_str().unwrap().into(),
                    c[1].as_str().unwrap().into(),
                    c[2].as_str().unwrap().into(),
                ));
            }
        }
        let mut sc = Scratch::default();
        for (c, b, a) in cands.iter().take(200) {
            std::hint::black_box(pair_prob(c, b, a, &mut sc));
        }
        let mut durs: Vec<f64> = cands
            .iter()
            .map(|(c, b, a)| {
                let t = Instant::now();
                std::hint::black_box(pair_prob(c, b, a, &mut sc));
                t.elapsed().as_secs_f64() * 1e6
            })
            .collect();
        durs.sort_by(|x, y| x.partial_cmp(y).unwrap());
        let pct = |q: f64| durs[((durs.len() as f64 * q) as usize).min(durs.len() - 1)];
        println!(
            "PERF per-candidate pair us p50={:.1} p99={:.1} n={}",
            pct(0.50),
            pct(0.99),
            durs.len()
        );
        let batch: Vec<(&str, &str, &str)> = cands[..MAX_CANDIDATES]
            .iter()
            .map(|(c, b, a)| (c.as_str(), b.as_str(), a.as_str()))
            .collect();
        let mut bdurs: Vec<f64> = (0..200)
            .map(|_| {
                let t = Instant::now();
                std::hint::black_box(pair_prob_batch(&batch, None));
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        bdurs.sort_by(|x, y| x.partial_cmp(y).unwrap());
        println!(
            "PERF 64-cand request ms p50={:.3} p99={:.3}",
            bdurs[100], bdurs[197]
        );
    }
}
